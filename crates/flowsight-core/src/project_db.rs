use crate::types::{
    BuildTarget, CompilerFlavor, DomainProfile, ProjectSourceKind, WorkspaceProjectModel,
};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use walkdir::WalkDir;

const SOURCE_EXTS: &[&str] = &["c", "cc", "cpp", "cxx", "c++", "cu", "m", "mm"];
const HEADER_EXTS: &[&str] = &["h", "hh", "hpp", "hxx", "inl", "ipp", "tpp", "inc", "ixx"];

pub fn is_source_ext(ext: &str) -> bool {
    SOURCE_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

pub fn is_header_ext(ext: &str) -> bool {
    HEADER_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

pub fn is_ignored_dir_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    matches!(
        low.as_str(),
        ".git"
            | ".svn"
            | ".hg"
            | ".vscode"
            | ".idea"
            | ".flowsight"
            | "node_modules"
            | "dist"
            | "obj"
            | "objects"
            | "listings"
            | "debugconfig"
            | "__pycache__"
            | "build"
            | "build_sim"
            | "cmake-build-debug"
            | "cmake-build-release"
    )
}

fn is_ignored_walk_dir(root: &Path, entry: &walkdir::DirEntry) -> bool {
    if entry.depth() == 0 || !entry.file_type().is_dir() {
        return false;
    }
    let name = entry.file_name().to_string_lossy();
    if is_ignored_dir_name(&name) {
        return true;
    }
    let low = name.to_ascii_lowercase();
    // Only ignore top-level Rust `target/` or build-artifact `out/` so real embedded dirs
    // like `src/target/stm32/` are never accidentally skipped.
    if entry.depth() == 1 && low == "target" && root.join("Cargo.toml").is_file() {
        return true;
    }
    if entry.depth() == 1
        && low == "out"
        && (entry.path().join("build").is_dir()
            || entry.path().join("compile_commands.json").is_file()
            || entry.path().join("Default").is_dir())
    {
        return true;
    }
    false
}

pub fn normalize_slash(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if let Some(unc_rest) = s
        .strip_prefix("//?/UNC/")
        .or_else(|| s.strip_prefix("//?/unc/"))
    {
        format!("//{}", unc_rest)
    } else if let Some(stripped) = s.strip_prefix("//?/") {
        stripped.to_string()
    } else {
        s
    }
}

pub fn read_text_auto(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        if let Ok(s) = std::str::from_utf8(&bytes[3..]) {
            return Some(s.to_string());
        }
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (decoded, _, _) = encoding_rs::UTF_16LE.decode(&bytes[2..]);
        return Some(decoded.into_owned());
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (decoded, _, _) = encoding_rs::UTF_16BE.decode(&bytes[2..]);
        return Some(decoded.into_owned());
    }
    if let Ok(utf8) = std::str::from_utf8(&bytes) {
        return Some(utf8.to_string());
    }
    let (decoded, _, _) = encoding_rs::GB18030.decode(&bytes);
    Some(decoded.into_owned())
}

/// Discover all C/C++ sources & headers across the entire workspace without any hard cap.
pub fn scan_all_code_files(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut sources = Vec::new();
    let mut headers = Vec::new();
    for entry in WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| !is_ignored_walk_dir(root, e))
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let p = entry.path();
        let Some(ext) = p.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if is_source_ext(ext) {
            sources.push(p.to_path_buf());
        } else if is_header_ext(ext) {
            headers.push(p.to_path_buf());
        }
    }
    sources.sort();
    headers.sort();
    (sources, headers)
}

fn ensure_scanned<'a>(
    slot: &'a mut Option<(Vec<PathBuf>, Vec<PathBuf>)>,
    root: &Path,
) -> (&'a [PathBuf], &'a [PathBuf]) {
    let pair = slot.get_or_insert_with(|| scan_all_code_files(root));
    (&pair.0, &pair.1)
}

fn has_linux_kbuild_marker(root: &Path) -> bool {
    if root.join("Kbuild").is_file() {
        return true;
    }
    if root.join("Makefile").is_file() {
        if let Some(mk) = read_text_auto(&root.join("Makefile")) {
            return mk.contains("obj-m")
                || mk.contains("obj-y")
                || mk.contains("obj-$(")
                || mk.contains("KERNELDIR");
        }
    }
    false
}

/// Discover unified zero-build workspace project model across 7 formats + #include reverse solver.
/// Lazily defers full-workspace `WalkDir` scanning so explicit project formats
/// (`compile_commands.json`, Keil `.uvprojx`, IAR `.ewp`, explicit `Makefile`) avoid walking
/// tens of thousands of unrelated SDK files on cold start.
pub fn discover_project_model(root_path: &Path) -> WorkspaceProjectModel {
    let root_canon = fs::canonicalize(root_path).unwrap_or_else(|_| root_path.to_path_buf());
    let mut scanned: Option<(Vec<PathBuf>, Vec<PathBuf>)> = None;

    let (msp_bytes, msp_source) = detect_linker_or_startup_stack(&root_canon);

    // 1. Existing compile_commands.json (supplement when partial CDB misses Qt/C++ subprojects)
    if let Some(cdb_path) = find_compile_commands_json(&root_canon) {
        if let Some(mut model) = parse_compile_commands_json(&root_canon, &cdb_path) {
            supplement_partial_cdb_model(&root_canon, &mut model, &mut scanned);
            attach_msp_info(&mut model, msp_bytes, msp_source);
            return model;
        }
    }

    // 2. Linux Kernel Kbuild / Makefile + .config
    if has_linux_kbuild_marker(&root_canon) {
        let (all_sources, all_headers) = ensure_scanned(&mut scanned, &root_canon);
        if let Some(mut model) = try_parse_linux_kbuild(&root_canon, all_sources, all_headers) {
            attach_msp_info(&mut model, msp_bytes, msp_source);
            return model;
        }
    }

    // 3. Keil MDK (.uvprojx / .uvproj) (no full workspace WalkDir needed)
    if let Some(keil_file) = find_file_with_exts(&root_canon, &["uvprojx", "uvproj"], 4) {
        if let Some(mut model) = parse_keil_uvproj(&root_canon, &keil_file) {
            attach_msp_info(&mut model, msp_bytes, msp_source);
            return model;
        }
    }

    // 4. IAR (.eww / .ewp) (no full workspace WalkDir needed)
    if let Some(mut model) = try_parse_iar(&root_canon) {
        attach_msp_info(&mut model, msp_bytes, msp_source);
        return model;
    }

    // 5. EIDE (.eide/eide.yml)
    let eide_path = root_canon.join(".eide").join("eide.yml");
    if eide_path.is_file() {
        let (all_sources, all_headers) = ensure_scanned(&mut scanned, &root_canon);
        if let Some(mut model) = parse_eide_yml(&root_canon, &eide_path, all_sources, all_headers) {
            attach_msp_info(&mut model, msp_bytes, msp_source);
            return model;
        }
    }

    // 6. Static CMakeLists.txt
    let cmake_root = root_canon.join("CMakeLists.txt");
    if cmake_root.is_file() {
        let (all_sources, all_headers) = ensure_scanned(&mut scanned, &root_canon);
        if let Some(mut model) = parse_cmake_static(&root_canon, all_sources, all_headers) {
            attach_msp_info(&mut model, msp_bytes, msp_source);
            return model;
        }
    }

    // 6b. Qt qmake (.pro / .pri / SUBDIRS)
    let pro_files = find_qmake_pro_files(&root_canon, 3);
    if !pro_files.is_empty() {
        if let Some(mut model) = parse_qmake_project(&root_canon, &pro_files) {
            attach_msp_info(&mut model, msp_bytes, msp_source);
            return model;
        }
    }

    // 7. Generic static Makefile
    if let Some(makefile_path) = find_makefile(&root_canon) {
        if let Some(mut model) =
            parse_makefile_static(&root_canon, &makefile_path, &mut scanned)
        {
            attach_msp_info(&mut model, msp_bytes, msp_source);
            return model;
        }
    }

    // 8. .vscode/c_cpp_properties.json
    let cpp_props = root_canon.join(".vscode").join("c_cpp_properties.json");
    if cpp_props.is_file() {
        let (all_sources, all_headers) = ensure_scanned(&mut scanned, &root_canon);
        if let Some(mut model) =
            parse_cpp_properties(&root_canon, &cpp_props, all_sources, all_headers)
        {
            attach_msp_info(&mut model, msp_bytes, msp_source);
            return model;
        }
    }

    // 9. Pure bare directory fallback -> #include Reverse Path Solver
    let (all_sources, all_headers) = match scanned {
        Some(pair) => pair,
        None => scan_all_code_files(&root_canon),
    };
    let inferred_incs = infer_include_dirs_from_sources(&root_canon, &all_sources, &all_headers);
    let domain = infer_domain_from_paths_and_files(&root_canon, &all_sources, &all_headers);
    let arch_bits = if domain == DomainProfile::EmbeddedMcu { 32 } else { 64 };

    WorkspaceProjectModel {
        root_dir: root_canon.clone(),
        domain_profile: domain,
        source_kind: ProjectSourceKind::IncludeInferred,
        targets: vec![BuildTarget {
            name: "Auto-Inferred (#include)".to_string(),
            project_file: None,
            compiler_flavor: CompilerFlavor::Unknown,
            arch_bits,
            target_abi: None,
            sources: all_sources.clone(),
            headers: Vec::new(),
            include_dirs: inferred_incs,
            defines: Vec::new(),
            excluded_files: Vec::new(),
            per_file_flags: HashMap::new(),
            msp_stack_bytes: msp_bytes,
            msp_stack_source: msp_source,
        }],
        active_target_index: 0,
        all_source_files: all_sources,
        all_header_files: all_headers,
    }
}

fn attach_msp_info(
    model: &mut WorkspaceProjectModel,
    msp_bytes: Option<u32>,
    msp_source: Option<String>,
) {
    for t in &mut model.targets {
        if t.msp_stack_bytes.is_none() {
            t.msp_stack_bytes = msp_bytes;
            t.msp_stack_source = msp_source.clone();
        }
    }
}

/// Synthesize a standard `compile_commands.json` into `out_dir` without touching the user repository.
pub fn synthesize_compile_commands(
    model: &WorkspaceProjectModel,
    target_idx: Option<usize>,
    out_dir: &Path,
) -> Result<PathBuf, String> {
    synthesize_compile_commands_detailed(model, target_idx, out_dir).map(|(p, _, _)| p)
}

fn is_cpp_source_ext(ext: &str) -> bool {
    matches!(ext, "cpp" | "cc" | "cxx" | "c++" | "mm")
}

/// Synthesize a standard `compile_commands.json` and return `(cdb_path, entry_count, primary_driver)`.
pub fn synthesize_compile_commands_detailed(
    model: &WorkspaceProjectModel,
    target_idx: Option<usize>,
    out_dir: &Path,
) -> Result<(PathBuf, usize, String), String> {
    let target = target_idx
        .and_then(|i| model.targets.get(i))
        .or_else(|| model.active_target())
        .ok_or_else(|| "No active build target".to_string())?;

    let dir_str = normalize_slash(&model.root_dir);
    let raw_c_compiler = match target.compiler_flavor {
        CompilerFlavor::Clang | CompilerFlavor::Armclang => "clang",
        CompilerFlavor::Msvc => "clang-cl",
        CompilerFlavor::IarRl78 => "rl78-elf-gcc",
        CompilerFlavor::KernelGcc => "gcc",
        _ if target.arch_bits == 32 && model.domain_profile == DomainProfile::EmbeddedMcu => {
            "arm-none-eabi-gcc"
        }
        _ => "gcc",
    };
    let raw_cpp_compiler = match target.compiler_flavor {
        CompilerFlavor::Clang | CompilerFlavor::Armclang => "clang++",
        CompilerFlavor::Msvc => "clang-cl",
        CompilerFlavor::IarRl78 => "rl78-elf-g++",
        CompilerFlavor::KernelGcc => "g++",
        _ if target.arch_bits == 32 && model.domain_profile == DomainProfile::EmbeddedMcu => {
            "arm-none-eabi-g++"
        }
        _ => "g++",
    };
    // If the cross-compiler binary (e.g. arm-none-eabi-gcc) is not installed on host PATH,
    // fall back to `clang --target=arm-none-eabi` so clangd doesn't silently switch to host x86_64/MSVC.
    let use_clang_cross_fallback = target.arch_bits == 32
        && !matches!(raw_c_compiler, "clang" | "clang-cl")
        && raw_c_compiler.contains("arm-none-eabi")
        && detect_query_driver(raw_c_compiler).is_none();
    let c_compiler = if use_clang_cross_fallback {
        "clang"
    } else {
        raw_c_compiler
    };
    let cpp_compiler = if use_clang_cross_fallback {
        "clang++"
    } else {
        raw_cpp_compiler
    };

    let mut shims: Vec<String> = Vec::new();
    match target.compiler_flavor {
        CompilerFlavor::Armcc => {
            // Avoid defining both `__CC_ARM` and `__GNUC__` simultaneously (which triggers AC5 inline-asm
            // syntax errors in CMSIS `cmsis_compiler.h`); expose GNU-compatible shims for clangd instead.
            shims.extend([
                "-D__GNUC__=4".into(),
                "-D__weak=__attribute__((weak))".into(),
                "-D__packed=__attribute__((packed))".into(),
                "-D__irq=".into(),
                "-D__align(x)=__attribute__((aligned(x)))".into(),
                "-D__forceinline=inline".into(),
                "-D__inline=inline".into(),
            ]);
        }
        CompilerFlavor::Armclang => {
            shims.extend([
                "-D__ARMCC_VERSION=6190000".into(),
                "-D__GNUC__=4".into(),
                "-D__weak=__attribute__((weak))".into(),
                "-D__packed=__attribute__((packed))".into(),
            ]);
        }
        CompilerFlavor::IarArm => {
            shims.extend([
                "-D__ICCARM__=1".into(),
                "-D__GNUC__=4".into(),
                "-D__weak=__attribute__((weak))".into(),
                "-D__packed=__attribute__((packed))".into(),
                "-D__no_init=".into(),
                "-D__root=".into(),
            ]);
        }
        CompilerFlavor::IarRl78 => {
            shims.extend([
                "-D__ICCRL78__=1".into(),
                "-D__near=".into(),
                "-D__far=".into(),
                "-D__saddr=".into(),
                "-D__sfr=".into(),
                "-D__interrupt=".into(),
            ]);
        }
        CompilerFlavor::KernelGcc => {
            shims.extend([
                "-D__KERNEL__=1".into(),
                "-D__user=".into(),
                "-D__iomem=".into(),
                "-D__init=".into(),
                "-D__exit=".into(),
                "-D__must_check=".into(),
            ]);
        }
        CompilerFlavor::Msvc => {}
        _ => {
            shims.extend([
                "-D__weak=__attribute__((weak))".into(),
                "-D__packed=__attribute__((packed))".into(),
            ]);
        }
    }

    let mut entries = Vec::with_capacity(target.sources.len());
    let mut has_cpp_entries = false;
    for src in &target.sources {
        let ext = src
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !is_source_ext(&ext) {
            continue;
        }
        let is_cpp_src = is_cpp_source_ext(&ext);
        if is_cpp_src {
            has_cpp_entries = true;
        }
        let driver = if is_cpp_src { cpp_compiler } else { c_compiler };
        let file_str = normalize_slash(src);
        let mut args = Vec::new();
        args.push(driver.to_string());
        let has_explicit_target_or_arch = target
            .per_file_flags
            .get(src)
            .map(|fs| {
                fs.iter()
                    .any(|f| f.starts_with("--target=") || f.starts_with("-march="))
            })
            .unwrap_or(false);
        let is_arm_32 = target.arch_bits == 32
            && !has_explicit_target_or_arch
            && (matches!(
                target.compiler_flavor,
                CompilerFlavor::Armcc | CompilerFlavor::Armclang | CompilerFlavor::IarArm
            ) || (model.domain_profile == DomainProfile::EmbeddedMcu
                && !matches!(target.compiler_flavor, CompilerFlavor::Msvc | CompilerFlavor::IarRl78)));
        let is_clang_cl = driver == "clang-cl";
        if is_arm_32 && matches!(driver, "clang" | "clang++") {
            args.push("--target=arm-none-eabi".to_string());
        }
        if is_cpp_src {
            let has_std = target
                .per_file_flags
                .get(src)
                .map(|fs| {
                    fs.iter().any(|f| {
                        let low = f.to_ascii_lowercase();
                        low.starts_with("-std=") || low.starts_with("/std:") || low.starts_with("-std:")
                    })
                })
                .unwrap_or(false);
            if !has_std {
                if is_clang_cl {
                    args.push("/std:c++17".to_string());
                } else {
                    args.push("-std=c++17".to_string());
                }
            }
        }
        args.push(if is_clang_cl { "/c".to_string() } else { "-c".to_string() });
        args.push(file_str.clone());
        args.extend(shims.iter().cloned());
        for inc in &target.include_dirs {
            args.push(format!("-I{}", normalize_slash(inc)));
        }
        for (k, v) in &target.defines {
            if let Some(val) = v {
                args.push(format!("-D{}={}", k, val));
            } else {
                args.push(format!("-D{}", k));
            }
        }
        if let Some(extra_flags) = target.per_file_flags.get(src) {
            for f in extra_flags {
                if is_clangd_incompatible_flag(f) {
                    continue;
                }
                if let Some(inc_path) = f.strip_prefix("-include=") {
                    if !inc_path.is_empty() {
                        if is_clang_cl {
                            args.push(format!("/FI{}", inc_path));
                        } else {
                            args.push("-include".to_string());
                            args.push(inc_path.to_string());
                        }
                    }
                    continue;
                }
                if !args.contains(f) {
                    args.push(f.clone());
                }
            }
        }
        let cmd = args
            .iter()
            .map(|a| {
                if a.contains(' ') || a.contains('"') {
                    format!("\"{}\"", a.replace('"', "\\\""))
                } else {
                    a.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");

        entries.push(json!({
            "directory": dir_str,
            "file": file_str,
            "arguments": args,
            "command": cmd,
        }));
    }

    let entry_count = entries.len();
    let primary_driver = if has_cpp_entries { cpp_compiler } else { c_compiler }.to_string();
    fs::create_dir_all(out_dir).map_err(|e| format!("Failed to create cdb dir: {}", e))?;
    let cdb_path = out_dir.join("compile_commands.json");
    let text = serde_json::to_string_pretty(&Value::Array(entries))
        .map_err(|e| format!("Failed to serialize compile_commands.json: {}", e))?;
    fs::write(&cdb_path, text).map_err(|e| format!("Failed to write compile_commands.json: {}", e))?;
    let _ = write_clangd_compat_config(&model.root_dir, out_dir, target.compiler_flavor);
    Ok((cdb_path, entry_count, primary_driver))
}

fn is_clangd_incompatible_flag(flag: &str) -> bool {
    matches!(
        flag,
        "--c99"
            | "-mthumb-interwork"
            | "-fconserve-stack"
            | "-mrecord-mcount"
            | "-mno-fp-ret-in-387"
    ) || flag.starts_with("--apcs")
        || flag.starts_with("-mindirect-branch")
}

/// Probe host `PATH` for a matching compiler binary usable as clangd `--query-driver`.
pub fn detect_query_driver(driver_name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    let candidates: Vec<String> = if cfg!(windows) {
        vec![format!("{}.exe", driver_name), driver_name.to_string()]
    } else {
        vec![driver_name.to_string()]
    };
    for dir in std::env::split_paths(&path_var) {
        for name in &candidates {
            let full = dir.join(name);
            if full.is_file() {
                return Some(normalize_slash(&full));
            }
        }
    }
    None
}

fn write_clangd_compat_config(
    _workspace_root: &Path,
    out_dir: &Path,
    flavor: CompilerFlavor,
) -> Result<(), String> {
    // Incompatible compiler flags are now stripped directly when synthesizing compile_commands.json
    // so clangd never needs to discover an invisible `.clangd` inside a cache subdirectory.
    if !matches!(
        flavor,
        CompilerFlavor::Armcc | CompilerFlavor::Armclang | CompilerFlavor::IarArm | CompilerFlavor::IarRl78 | CompilerFlavor::KernelGcc
    ) {
        return Ok(());
    }
    let clangd_path = out_dir.join(".clangd");
    let content = "\
CompileFlags:
  Remove:
    - --c99
    - --apcs*
    - -mthumb-interwork
    - -fconserve-stack
    - -mrecord-mcount
    - -mno-fp-ret-in-387
    - -mindirect-branch*
";
    fs::write(&clangd_path, content).map_err(|e| format!("Failed to write .clangd: {}", e))
}

/// Reverse #include solver: inspects `#include "a/b/c.h"` across files and matches path suffixes
/// against all discovered headers to infer the exact minimal set of `-I` root directories.
pub fn infer_include_dirs_from_sources(
    root: &Path,
    sources: &[PathBuf],
    headers: &[PathBuf],
) -> Vec<PathBuf> {
    static INC_RE: OnceLock<Regex> = OnceLock::new();
    let inc_re = INC_RE.get_or_init(|| Regex::new(r#"#\s*include\s*["<]([^">]+)[">]"#).unwrap());

    // Build map: lowercase header filename -> list of canonical paths
    let mut by_filename: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for h in headers {
        if let Some(fname) = h.file_name().and_then(|s| s.to_str()) {
            by_filename
                .entry(fname.to_ascii_lowercase())
                .or_default()
                .push(h.clone());
        }
    }

    let mut dir_scores: HashMap<PathBuf, usize> = HashMap::new();
    dir_scores.insert(root.to_path_buf(), 1);

    for f in sources.iter().chain(headers.iter()) {
        let Some(txt) = read_text_auto(f) else {
            continue;
        };
        for caps in inc_re.captures_iter(&txt) {
            let inc_raw = caps[1].replace('\\', "/");
            let inc_parts: Vec<&str> = inc_raw.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
            let Some(fname) = inc_parts.last() else {
                continue;
            };
            let Some(candidates) = by_filename.get(&fname.to_ascii_lowercase()) else {
                continue;
            };
            for cand in candidates {
                let norm_cand = normalize_slash(cand);
                let suffix = format!("/{}", inc_parts.join("/"));
                let matched = norm_cand
                    .to_ascii_lowercase()
                    .ends_with(&suffix.to_ascii_lowercase())
                    && norm_cand.len() >= suffix.len()
                    && norm_cand.is_char_boundary(norm_cand.len() - suffix.len());
                if matched {
                    let prefix = &norm_cand[..norm_cand.len() - suffix.len()];
                    let inc_root = if prefix.is_empty() {
                        PathBuf::from("/")
                    } else {
                        PathBuf::from(prefix)
                    };
                    if inc_root.is_dir() {
                        let canon = fs::canonicalize(&inc_root).unwrap_or(inc_root);
                        *dir_scores.entry(canon).or_insert(0) += 1;
                    }
                }
            }
        }
    }

    let mut ranked: Vec<(PathBuf, usize)> = dir_scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().map(|(p, _)| p).collect()
}

fn infer_domain_from_paths_and_files(
    root: &Path,
    sources: &[PathBuf],
    headers: &[PathBuf],
) -> DomainProfile {
    let mut kbuild_hits = 0usize;
    let mut mcu_hits = 0usize;

    if root.join("Kconfig").is_file() && root.join("arch").is_dir() && root.join("drivers").is_dir() {
        return DomainProfile::LinuxKernel;
    }

    for f in sources.iter().chain(headers.iter()).take(120) {
        let s = normalize_slash(f).to_ascii_lowercase();
        if s.contains("stm32")
            || s.contains("gd32")
            || s.contains("apm32")
            || s.contains("freertos")
            || s.contains("rtthread")
            || s.contains("cmsis")
            || s.contains("tx_api")
            || s.contains("fx_api")
        {
            mcu_hits += 1;
        }
        if let Some(txt) = read_text_auto(f) {
            if txt.contains("linux/module.h")
                || txt.contains("linux/platform_device.h")
                || txt.contains("linux/i2c.h")
                || txt.contains("module_init(")
            {
                kbuild_hits += 2;
            }
            if txt.contains("_IRQHandler") || txt.contains("xTaskCreate") || txt.contains("HAL_Init") {
                mcu_hits += 1;
            }
        }
    }

    if kbuild_hits >= 2 {
        DomainProfile::LinuxKernel
    } else if mcu_hits >= 2 {
        DomainProfile::EmbeddedMcu
    } else {
        DomainProfile::GeneralCcpp
    }
}

// ============================================================================
// 1. compile_commands.json
// ============================================================================

fn find_compile_commands_json(root: &Path) -> Option<PathBuf> {
    for rel in [
        "compile_commands.json",
        "build/compile_commands.json",
        "build/Debug/compile_commands.json",
        "build/Release/compile_commands.json",
        "builddir/compile_commands.json",
        "out/compile_commands.json",
        "Debug/compile_commands.json",
        "Release/compile_commands.json",
        "cmake-build-debug/compile_commands.json",
        "cmake-build-release/compile_commands.json",
        ".vscode/compile_commands.json",
    ] {
        let p = root.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    // Also support CMake Presets layout: `out/build/<preset>/compile_commands.json`
    // and PlatformIO layout: `.pio/build/<env>/compile_commands.json`
    for parent_rel in ["out/build", ".pio/build"] {
        let dir = root.join(parent_rel);
        if let Ok(rd) = fs::read_dir(&dir) {
            let mut presets: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path().join("compile_commands.json"))
                .filter(|p| p.is_file())
                .collect();
            presets.sort();
            if let Some(first) = presets.into_iter().next() {
                return Some(first);
            }
        }
    }
    // Check `CMakePresets.json` / `CMakeUserPresets.json` `configurePresets[*].binaryDir`
    for preset_name in ["CMakeUserPresets.json", "CMakePresets.json"] {
        let pf = root.join(preset_name);
        if let Some(txt) = read_text_auto(&pf) {
            if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                if let Some(arr) = v.get("configurePresets").and_then(|x| x.as_array()) {
                    for p in arr {
                        let name = p.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        if let Some(bdir) = p.get("binaryDir").and_then(|x| x.as_str()) {
                            let resolved = bdir
                                .replace("${sourceDir}", &normalize_slash(root))
                                .replace("${presetName}", name);
                            if !resolved.contains("${") {
                                let cand = PathBuf::from(resolved).join("compile_commands.json");
                                if cand.is_file() {
                                    return Some(cand);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn shell_split(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '\\' if in_double => {
                if let Some(&next) = chars.peek() {
                    if next == '"' {
                        // Windows trailing backslash in path `"C:\dir\"` followed by delimiter:
                        // treat `\` as literal path separator and let `"` close the quote.
                        let lookahead = chars.clone().nth(1);
                        let looks_win_path = cur.contains(':') || cur.contains('\\');
                        if looks_win_path && (lookahead.is_none() || lookahead.unwrap().is_whitespace())
                        {
                            cur.push('\\');
                        } else {
                            cur.push(chars.next().unwrap());
                        }
                    } else if next == '\\' {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            }
            '\\' if !in_single && !in_double => {
                if let Some(&next) = chars.peek() {
                    if next == ' ' || next == '"' || next == '\'' {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            }
            ch if ch.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn expand_response_files(tokens: Vec<String>, base_dir: &Path, depth: u8) -> Vec<String> {
    expand_response_files_with_parent(tokens, base_dir, None, depth)
}

fn expand_response_files_with_parent(
    tokens: Vec<String>,
    base_dir: &Path,
    rsp_parent: Option<&Path>,
    depth: u8,
) -> Vec<String> {
    if depth >= 4 {
        return tokens;
    }
    let mut out = Vec::with_capacity(tokens.len());
    for tok in tokens {
        if let Some(rsp_raw) = tok.strip_prefix('@') {
            if !rsp_raw.is_empty() {
                // GCC/Clang/MSVC resolve `@rsp` relative to working directory (`base_dir`) first,
                // falling back to the enclosing response file's parent directory for nested `@sub.rsp`.
                let resolved_rsp = resolve_existing_path(base_dir, rsp_raw).or_else(|| {
                    rsp_parent.and_then(|parent| resolve_existing_path(parent, rsp_raw))
                });
                if let Some(rsp_path) = resolved_rsp {
                    if let Some(txt) = read_text_auto(&rsp_path) {
                        let sub = shell_split(&txt);
                        out.extend(expand_response_files_with_parent(
                            sub,
                            base_dir,
                            rsp_path.parent(),
                            depth + 1,
                        ));
                        continue;
                    }
                }
            }
        }
        out.push(tok);
    }
    out
}

fn detect_compiler_flavor(bin: &str) -> (CompilerFlavor, u8) {
    let low = bin.to_ascii_lowercase().replace('\\', "/");
    if low.contains("armclang") {
        (CompilerFlavor::Armclang, 32)
    } else if low.contains("armcc") {
        (CompilerFlavor::Armcc, 32)
    } else if low.contains("iccarm") {
        (CompilerFlavor::IarArm, 32)
    } else if low.contains("iccrl78") || low.contains("avr-gcc") || low.contains("msp430-gcc") || low.contains("c51") {
        (CompilerFlavor::IarRl78, 16)
    } else if low.contains("arm-none-eabi")
        || low.contains("arm-linux-gnueabi")
        || low.contains("riscv32")
        || low.contains("riscv-none-elf")
        || low.contains("xtensa")
    {
        (CompilerFlavor::Gcc, 32)
    } else if low.contains("clang-cl") || low.ends_with("/cl.exe") || low == "cl" || low == "cl.exe" {
        let is_msvc_32 = (low.contains("/x86/cl") || low.contains("/arm/cl"))
            && !low.contains("/x64/")
            && !low.contains("/arm64/");
        (CompilerFlavor::Msvc, if is_msvc_32 { 32 } else { 64 })
    } else if low.contains("clang") {
        (CompilerFlavor::Clang, 64)
    } else if low.contains("gcc") || low.contains("g++") || low.ends_with("/cc") || low == "cc" {
        (CompilerFlavor::Gcc, 64)
    } else {
        (CompilerFlavor::Unknown, 64)
    }
}

#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn resolve_case_insensitive_walk(candidate: &Path) -> Option<PathBuf> {
    let mut norm = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                norm.pop();
            }
            other => norm.push(other.as_os_str()),
        }
    }
    if norm.exists() {
        return Some(fs::canonicalize(&norm).unwrap_or(norm));
    }
    let mut missing: Vec<String> = Vec::new();
    let mut cur = norm.as_path();
    while !cur.exists() {
        let name = cur.file_name()?.to_str()?.to_string();
        missing.push(name);
        cur = cur.parent()?;
    }
    let mut resolved = cur.to_path_buf();
    for seg in missing.into_iter().rev() {
        let mut matched_next = None;
        let rd = fs::read_dir(&resolved).ok()?;
        for entry in rd.flatten() {
            let fname = entry.file_name();
            if let Some(s) = fname.to_str() {
                if s.eq_ignore_ascii_case(&seg) {
                    matched_next = Some(entry.path());
                    break;
                }
            }
        }
        resolved = matched_next?;
    }
    Some(fs::canonicalize(&resolved).unwrap_or(resolved))
}

pub(crate) fn resolve_existing_path(base_dir: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return None;
    }
    let norm = trimmed.replace('\\', "/");
    let candidate = if Path::new(&norm).is_absolute() {
        PathBuf::from(&norm)
    } else {
        base_dir.join(&norm)
    };
    if let Ok(canon) = fs::canonicalize(&candidate) {
        return Some(canon);
    }
    if candidate.exists() {
        return Some(candidate);
    }
    #[cfg(not(windows))]
    {
        return resolve_case_insensitive_walk(&candidate);
    }
    #[cfg(windows)]
    {
        None
    }
}

fn parse_define_token(raw: &str) -> Option<(String, Option<String>)> {
    let t = raw.trim().trim_matches('"').trim_matches('\'');
    let t = t
        .strip_prefix("-D")
        .or_else(|| t.strip_prefix("/D"))
        .unwrap_or(t)
        .trim();
    if t.is_empty() {
        return None;
    }
    if let Some((k, v)) = t.split_once('=') {
        let key = k.trim();
        if key.is_empty() {
            return None;
        }
        Some((key.to_string(), Some(v.trim().to_string())))
    } else {
        Some((t.to_string(), None))
    }
}

fn parse_compile_commands_json(
    root: &Path,
    cdb_path: &Path,
) -> Option<WorkspaceProjectModel> {
    let text = read_text_auto(cdb_path)?;
    let val: Value = serde_json::from_str(&text).ok()?;
    let arr = val.as_array()?;
    if arr.is_empty() {
        return None;
    }

    let mut sources = Vec::new();
    let mut seen_src = HashSet::new();
    let mut include_dirs = Vec::new();
    let mut seen_inc = HashSet::new();
    let mut defines: Vec<(String, Option<String>)> = Vec::new();
    let mut def_order: Vec<String> = Vec::new();
    let mut def_counts: HashMap<String, (Option<String>, usize)> = HashMap::new();
    let mut tu_count = 0usize;
    let mut per_file_flags: HashMap<PathBuf, Vec<String>> = HashMap::new();
    let mut flavor = CompilerFlavor::Unknown;
    let mut arch_bits = 64u8;

    for item in arr {
        let dir_str = item.get("directory").and_then(|v| v.as_str()).unwrap_or("");
        let base_dir = if !dir_str.is_empty() {
            PathBuf::from(dir_str)
        } else {
            root.to_path_buf()
        };

        let mut src_path_opt: Option<PathBuf> = None;
        if let Some(fstr) = item.get("file").and_then(|v| v.as_str()) {
            if let Some(p) = resolve_existing_path(&base_dir, fstr) {
                let is_c_cpp = p
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(is_source_ext)
                    .unwrap_or(false);
                if is_c_cpp {
                    if seen_src.insert(p.clone()) {
                        sources.push(p.clone());
                    }
                    src_path_opt = Some(p);
                }
            }
        }

        let raw_tokens: Vec<String> =
            if let Some(args) = item.get("arguments").and_then(|v| v.as_array()) {
                args.iter()
                    .filter_map(|a| a.as_str().map(|s| s.to_string()))
                    .collect()
            } else if let Some(cmd) = item.get("command").and_then(|v| v.as_str()) {
                shell_split(cmd)
            } else {
                Vec::new()
            };
        let tokens = expand_response_files(raw_tokens, &base_dir, 0);

        if flavor == CompilerFlavor::Unknown {
            if let Some(first) = tokens.first() {
                let (fl, bits) = detect_compiler_flavor(first);
                flavor = fl;
                arch_bits = bits;
            }
        }

        let mut tu_seen_defs: HashSet<String> = HashSet::new();
        if src_path_opt.is_some() {
            tu_count += 1;
        }
        let mut i = 0;
        while i < tokens.len() {
            let tok = &tokens[i];
            if tok == "-I"
                || tok == "-isystem"
                || tok == "-iquote"
                || tok == "-idirafter"
                || tok == "-imsvc"
                || tok == "-external:I"
                || tok == "/I"
                || tok == "/imsvc"
                || tok == "/external:I"
            {
                if let Some(next) = tokens.get(i + 1) {
                    if let Some(p) = resolve_existing_path(&base_dir, next) {
                        if p.is_dir() && seen_inc.insert(p.clone()) {
                            include_dirs.push(p);
                        }
                    }
                    i += 2;
                    continue;
                }
            } else if let Some(rest) = tok
                .strip_prefix("-I")
                .or_else(|| tok.strip_prefix("-isystem"))
                .or_else(|| tok.strip_prefix("-iquote"))
                .or_else(|| tok.strip_prefix("-idirafter"))
                .or_else(|| tok.strip_prefix("-imsvc"))
                .or_else(|| tok.strip_prefix("-external:I"))
                .or_else(|| tok.strip_prefix("/I"))
                .or_else(|| tok.strip_prefix("/imsvc"))
                .or_else(|| tok.strip_prefix("/external:I"))
            {
                if !rest.is_empty() {
                    if let Some(p) = resolve_existing_path(&base_dir, rest) {
                        if p.is_dir() && seen_inc.insert(p.clone()) {
                            include_dirs.push(p);
                        }
                    }
                }
            } else if tok == "-D" || tok == "/D" {
                if let Some(next) = tokens.get(i + 1) {
                    if let Some((k, v)) = parse_define_token(next) {
                        if let Some(ref sp) = src_path_opt {
                            let flag = match &v {
                                Some(val) => format!("-D{}={}", k, val),
                                None => format!("-D{}", k),
                            };
                            per_file_flags.entry(sp.clone()).or_default().push(flag);
                        }
                        if tu_seen_defs.insert(k.clone()) {
                            def_counts
                                .entry(k.clone())
                                .and_modify(|e| e.1 += 1)
                                .or_insert_with(|| {
                                    def_order.push(k);
                                    (v, 1)
                                });
                        }
                    }
                    i += 2;
                    continue;
                }
            } else if let Some(rest) = tok.strip_prefix("-D").or_else(|| tok.strip_prefix("/D")) {
                if let Some((k, v)) = parse_define_token(rest) {
                    if let Some(ref sp) = src_path_opt {
                        let flag = match &v {
                            Some(val) => format!("-D{}={}", k, val),
                            None => format!("-D{}", k),
                        };
                        per_file_flags.entry(sp.clone()).or_default().push(flag);
                    }
                    if tu_seen_defs.insert(k.clone()) {
                        def_counts
                            .entry(k.clone())
                            .and_modify(|e| e.1 += 1)
                            .or_insert_with(|| {
                                def_order.push(k);
                                (v, 1)
                            });
                    }
                }
            } else if tok == "-U" || tok == "/U" {
                if let Some(next) = tokens.get(i + 1) {
                    let key = next.trim();
                    if !key.is_empty() {
                        if let Some(ref sp) = src_path_opt {
                            per_file_flags
                                .entry(sp.clone())
                                .or_default()
                                .push(format!("-U{}", key));
                        }
                    }
                    i += 2;
                    continue;
                }
            } else if let Some(rest) = tok.strip_prefix("-U").or_else(|| tok.strip_prefix("/U")) {
                let key = rest.trim();
                if !key.is_empty() {
                    if let Some(ref sp) = src_path_opt {
                        per_file_flags
                            .entry(sp.clone())
                            .or_default()
                            .push(format!("-U{}", key));
                    }
                }
            } else if tok == "-include" || tok == "-imacros" || tok == "/FI" {
                if let Some(next) = tokens.get(i + 1) {
                    if let Some(p) = resolve_existing_path(&base_dir, next) {
                        if let Some(parent) = p.parent() {
                            if parent.is_dir() && seen_inc.insert(parent.to_path_buf()) {
                                include_dirs.push(parent.to_path_buf());
                            }
                        }
                        if let Some(ref sp) = src_path_opt {
                            per_file_flags
                                .entry(sp.clone())
                                .or_default()
                                .push(format!("-include={}", normalize_slash(&p)));
                        }
                    }
                    i += 2;
                    continue;
                }
            } else if let Some(rest) = tok.strip_prefix("/FI") {
                if !rest.is_empty() {
                    if let Some(p) = resolve_existing_path(&base_dir, rest) {
                        if let Some(ref sp) = src_path_opt {
                            per_file_flags
                                .entry(sp.clone())
                                .or_default()
                                .push(format!("-include={}", normalize_slash(&p)));
                        }
                    }
                }
            } else if tok == "--sysroot" {
                if let Some(next) = tokens.get(i + 1) {
                    if let Some(ref sp) = src_path_opt {
                        per_file_flags
                            .entry(sp.clone())
                            .or_default()
                            .push(format!("--sysroot={}", next));
                    }
                    i += 2;
                    continue;
                }
            } else if tok.starts_with("-std=")
                || tok.starts_with("/std:")
                || tok.starts_with("-std:")
                || tok == "/Zc:__cplusplus"
                || tok.starts_with("--target=")
                || tok.starts_with("--sysroot=")
                || tok.starts_with("-mcpu=")
                || tok.starts_with("-mfpu=")
                || tok.starts_with("-mfloat-abi=")
                || tok.starts_with("-march=")
                || tok.starts_with("/arch:")
                || tok == "-mthumb"
                || tok == "-m32"
                || tok == "-m64"
            {
                let low_tok = tok.to_ascii_lowercase();
                if low_tok == "-m32"
                    || low_tok == "-mthumb"
                    || low_tok == "/arch:ia32"
                    || low_tok == "/arch:sse"
                    || low_tok == "/arch:sse2"
                    || low_tok.starts_with("--target=arm")
                    || low_tok.starts_with("--target=thumb")
                    || low_tok.starts_with("--target=riscv32")
                    || low_tok.starts_with("--target=i686")
                    || low_tok.starts_with("--target=i386")
                    || low_tok.starts_with("-march=rv32")
                {
                    arch_bits = 32;
                } else if low_tok == "-m64" || low_tok.starts_with("--target=aarch64") || low_tok.starts_with("--target=x86_64") {
                    arch_bits = 64;
                }
                if let Some(ref sp) = src_path_opt {
                    per_file_flags.entry(sp.clone()).or_default().push(tok.clone());
                }
            }
            i += 1;
        }
    }

    if sources.is_empty() {
        return None;
    }

    // Only promote `-D` into global `target.defines` if shared by at least half of TUs
    // (or when there is a single TU). TU-specific `-D` (e.g. `-DUNIT_TEST` on one test file)
    // stays isolated in `per_file_flags` so it never pollutes production sources or headers.
    let min_global_tus = if tu_count <= 2 { 1 } else { (tu_count + 1) / 2 };
    for k in def_order {
        if let Some((val, cnt)) = def_counts.remove(&k) {
            if cnt >= min_global_tus {
                defines.push((k, val));
            }
        }
    }

    let is_kernel = defines.iter().any(|(k, _)| k == "__KERNEL__")
        || include_dirs
            .iter()
            .any(|p| normalize_slash(p).contains("include/linux"));
    let domain = if is_kernel {
        DomainProfile::LinuxKernel
    } else if arch_bits == 32 || flavor == CompilerFlavor::Armcc || flavor == CompilerFlavor::Armclang
    {
        DomainProfile::EmbeddedMcu
    } else {
        infer_domain_from_paths_and_files(root, &sources, &[])
    };

    Some(WorkspaceProjectModel {
        root_dir: root.to_path_buf(),
        domain_profile: domain,
        source_kind: ProjectSourceKind::CompileCommands,
        targets: vec![BuildTarget {
            name: "compile_commands.json".to_string(),
            project_file: Some(cdb_path.to_path_buf()),
            compiler_flavor: flavor,
            arch_bits,
            target_abi: None,
            sources: sources.clone(),
            headers: Vec::new(),
            include_dirs,
            defines,
            excluded_files: Vec::new(),
            per_file_flags,
            msp_stack_bytes: None,
            msp_stack_source: None,
        }],
        active_target_index: 0,
        all_source_files: sources,
        all_header_files: Vec::new(),
    })
}

/// Detect hybrid repositories where `compile_commands.json` only covers a small subset
/// (or misses sibling Qt `.pro` subprojects). Preserves the original CDB target while
/// appending discovered `.pro` targets and a combined workspace target when coverage is low.
fn supplement_partial_cdb_model(
    root: &Path,
    model: &mut WorkspaceProjectModel,
    scanned: &mut Option<(Vec<PathBuf>, Vec<PathBuf>)>,
) {
    let Some(cdb_target) = model.targets.first().cloned() else {
        return;
    };
    let cdb_set: HashSet<PathBuf> = cdb_target.sources.iter().cloned().collect();
    let pro_files = find_qmake_pro_files(root, 3);
    let qmake_model = if !pro_files.is_empty() {
        parse_qmake_project(root, &pro_files)
    } else {
        None
    };

    let has_uncovered_qmake = qmake_model.as_ref().map(|qm| {
        qm.all_source_files
            .iter()
            .any(|s| !cdb_set.contains(s))
    }).unwrap_or(false);

    // Avoid full WalkDir on large single-CDB workspaces unless CDB is small or has uncovered qmake
    let mut uncovered_sources: Vec<PathBuf> = Vec::new();
    let mut extra_headers: Vec<PathBuf> = Vec::new();
    let mut low_coverage = false;

    if has_uncovered_qmake || cdb_target.sources.len() <= 200 {
        let (all_sources, all_headers) = ensure_scanned(scanned, root);
        for s in all_sources {
            if !cdb_set.contains(s) {
                uncovered_sources.push(s.clone());
            }
        }
        extra_headers.extend(all_headers.iter().cloned());
        if !all_sources.is_empty() && uncovered_sources.len() >= 2 {
            let coverage = cdb_target.sources.len() as f64 / all_sources.len() as f64;
            if coverage < 0.60 {
                low_coverage = true;
            }
        }
    }

    if !has_uncovered_qmake && !low_coverage {
        return;
    }

    let mut merged_sources = cdb_target.sources.clone();
    let mut seen_src: HashSet<PathBuf> = merged_sources.iter().cloned().collect();
    let mut merged_headers = cdb_target.headers.clone();
    let mut seen_hdr: HashSet<PathBuf> = merged_headers.iter().cloned().collect();
    let mut merged_incs = cdb_target.include_dirs.clone();
    let mut seen_inc: HashSet<PathBuf> = merged_incs.iter().cloned().collect();
    let mut merged_defs = cdb_target.defines.clone();
    let mut seen_def: HashSet<String> = merged_defs.iter().map(|(k, _)| k.clone()).collect();

    if let Some(qm) = qmake_model {
        for qt_target in qm.targets {
            for s in &qt_target.sources {
                if seen_src.insert(s.clone()) {
                    merged_sources.push(s.clone());
                }
            }
            for h in &qt_target.headers {
                if seen_hdr.insert(h.clone()) {
                    merged_headers.push(h.clone());
                }
            }
            for inc in &qt_target.include_dirs {
                if seen_inc.insert(inc.clone()) {
                    merged_incs.push(inc.clone());
                }
            }
            for (k, v) in &qt_target.defines {
                if seen_def.insert(k.clone()) {
                    merged_defs.push((k.clone(), v.clone()));
                }
            }
            model.targets.push(qt_target);
        }
    }

    for s in &uncovered_sources {
        if seen_src.insert(s.clone()) {
            merged_sources.push(s.clone());
        }
    }
    for h in &extra_headers {
        if seen_hdr.insert(h.clone()) {
            merged_headers.push(h.clone());
        }
    }

    for inc in infer_include_dirs_from_sources(root, &merged_sources, &merged_headers) {
        if seen_inc.insert(inc.clone()) {
            merged_incs.push(inc);
        }
    }

    let combined_idx = model.targets.len();
    model.targets.push(BuildTarget {
        name: "Workspace (CDB + Supplement)".to_string(),
        project_file: cdb_target.project_file.clone(),
        compiler_flavor: cdb_target.compiler_flavor,
        arch_bits: cdb_target.arch_bits,
        target_abi: cdb_target.target_abi,
        sources: merged_sources.clone(),
        headers: merged_headers.clone(),
        include_dirs: merged_incs,
        defines: merged_defs,
        excluded_files: Vec::new(),
        per_file_flags: cdb_target.per_file_flags,
        msp_stack_bytes: cdb_target.msp_stack_bytes,
        msp_stack_source: cdb_target.msp_stack_source,
    });
    model.active_target_index = combined_idx;
    model.all_source_files = merged_sources;
    model.all_header_files = merged_headers;
}

// ============================================================================
// 6b. Qt qmake (.pro / .pri / SUBDIRS) Static Parser
// ============================================================================

fn find_qmake_pro_files(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = WalkDir::new(root)
        .max_depth(max_depth)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || !is_ignored_dir_name(&e.file_name().to_string_lossy())
        })
        .flatten()
        .filter(|e| {
            e.file_type().is_file()
                && e.path()
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("pro"))
                    .unwrap_or(false)
        })
        .map(|e| fs::canonicalize(e.path()).unwrap_or_else(|_| e.path().to_path_buf()))
        .collect();
    found.sort_by_key(|p| (p.components().count(), p.clone()));
    found.dedup();
    found
}

#[derive(Default)]
struct QmakeEvalAcc {
    template: String,
    sources: Vec<PathBuf>,
    headers: Vec<PathBuf>,
    include_dirs: Vec<PathBuf>,
    defines: Vec<(String, Option<String>)>,
    qt_modules: Vec<String>,
    subdirs: Vec<PathBuf>,
    vars: HashMap<String, Vec<String>>,
    visited_files: HashSet<PathBuf>,
}

fn expand_qmake_vars(token: &str, pro_dir: &Path, vars: &HashMap<String, Vec<String>>) -> String {
    let dir_str = normalize_slash(pro_dir);
    let mut out = token
        .trim_matches('"')
        .trim_matches('\'')
        .replace("$${PWD}", &dir_str)
        .replace("$$PWD", &dir_str)
        .replace("$${_PRO_FILE_PWD_}", &dir_str)
        .replace("$$_PRO_FILE_PWD_", &dir_str)
        .replace("$${PRO_FILE_PWD}", &dir_str)
        .replace("$$PRO_FILE_PWD", &dir_str)
        .replace("$${OUT_PWD}", &dir_str)
        .replace("$$OUT_PWD", &dir_str);
    let mut sorted_keys: Vec<(&String, &Vec<String>)> = vars.iter().collect();
    // Expand longer variable names first so `$$A` never corrupts `$$AB`.
    sorted_keys.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(b.0)));
    for (k, vals) in sorted_keys {
        if vals.is_empty() {
            continue;
        }
        let joined = vals.join(" ");
        let brace_pat = format!("$${{{}}}", k);
        let plain_pat = format!("$${}", k);
        if out.contains(&brace_pat) {
            out = out.replace(&brace_pat, &joined);
        }
        if out.contains(&plain_pat) {
            out = out.replace(&plain_pat, &joined);
        }
    }
    out
}

fn join_qmake_continuations(text: &str) -> Vec<String> {
    let mut logical = Vec::new();
    let mut cur = String::new();
    for raw_line in text.lines() {
        let without_comment = strip_qmake_comment(raw_line);
        let trimmed = without_comment.trim();
        if trimmed.is_empty() {
            if !cur.is_empty() {
                logical.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if let Some(prefix) = trimmed.strip_suffix('\\') {
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(prefix.trim());
        } else {
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(trimmed);
            logical.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        logical.push(cur);
    }
    logical
}

fn strip_qmake_comment(line: &str) -> &str {
    let mut in_sq = false;
    let mut in_dq = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_dq => in_sq = !in_sq,
            '"' if !in_sq => in_dq = !in_dq,
            '#' if !in_sq && !in_dq => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_qmake_file_into(file_path: &Path, acc: &mut QmakeEvalAcc) {
    let canon = fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    if !acc.visited_files.insert(canon.clone()) {
        return;
    }
    let Some(text) = read_text_auto(&canon) else {
        return;
    };
    let pro_dir = canon.parent().unwrap_or(Path::new("."));
    let mut subdir_overrides: HashMap<String, String> = HashMap::new();
    let mut raw_subdirs: Vec<String> = Vec::new();

    for line in join_qmake_continuations(&text) {
        // Strip leading conditional scope prefixes like `win32:` / `unix: !macx:` or trailing `{` / `}`
        let mut stmt = line.trim().trim_matches('{').trim_matches('}').trim();
        if stmt.is_empty() {
            continue;
        }
        // Handle `include(foo.pri)` anywhere on statement
        if let Some(inc_pos) = stmt.find("include(") {
            let after = &stmt[inc_pos + "include(".len()..];
            if let Some(close) = after.find(')') {
                let raw_inc = after[..close].trim();
                let expanded = expand_qmake_vars(raw_inc, pro_dir, &acc.vars);
                if let Some(inc_path) = resolve_existing_path(pro_dir, &expanded) {
                    parse_qmake_file_into(&inc_path, acc);
                }
            }
            continue;
        }
        // Peel scope prefix `cond: VAR += val` (avoid splitting Windows drive letters `C:\...`)
        loop {
            let Some(colon_idx) = stmt.find(':') else {
                break;
            };
            let lhs = stmt[..colon_idx].trim();
            let rhs = stmt[colon_idx + 1..].trim();
            if lhs.len() <= 1 || lhs.contains('=') || lhs.contains('/') || lhs.contains('\\') {
                break;
            }
            if rhs.contains('=') || rhs.starts_with("include(") {
                stmt = rhs;
            } else {
                break;
            }
        }
        if let Some(inc_pos) = stmt.find("include(") {
            let after = &stmt[inc_pos + "include(".len()..];
            if let Some(close) = after.find(')') {
                let raw_inc = after[..close].trim();
                let expanded = expand_qmake_vars(raw_inc, pro_dir, &acc.vars);
                if let Some(inc_path) = resolve_existing_path(pro_dir, &expanded) {
                    parse_qmake_file_into(&inc_path, acc);
                }
            }
            continue;
        }

        // Parse assignment: VAR (+= | -= | *= | =) VALUES
        let (var_raw, op, val_raw) = if let Some(idx) = stmt.find("+=") {
            (&stmt[..idx], "+=", &stmt[idx + 2..])
        } else if let Some(idx) = stmt.find("-=") {
            (&stmt[..idx], "-=", &stmt[idx + 2..])
        } else if let Some(idx) = stmt.find("*=") {
            (&stmt[..idx], "*=", &stmt[idx + 2..])
        } else if let Some(idx) = stmt.find('=') {
            (&stmt[..idx], "=", &stmt[idx + 1..])
        } else {
            continue;
        };

        let var_name = var_raw.trim();
        let vals: Vec<String> = shell_split(val_raw.trim())
            .into_iter()
            .map(|t| expand_qmake_vars(&t, pro_dir, &acc.vars))
            .filter(|t| !t.is_empty())
            .collect();

        // Track `subname.file = ...` / `subname.subdir = ...`
        if let Some((sub_key, attr)) = var_name.rsplit_once('.') {
            if matches!(attr, "file" | "subdir") {
                if let Some(v) = vals.first() {
                    subdir_overrides.insert(sub_key.trim().to_string(), v.clone());
                }
                continue;
            }
        }

        match var_name {
            "TEMPLATE" => {
                if let Some(t) = vals.first() {
                    acc.template = t.to_ascii_lowercase();
                }
            }
            "SOURCES" => {
                for v in &vals {
                    if let Some(p) = resolve_existing_path(pro_dir, v) {
                        if op == "-=" {
                            acc.sources.retain(|x| x != &p);
                        } else if !acc.sources.contains(&p) {
                            acc.sources.push(p);
                        }
                    }
                }
            }
            "HEADERS" => {
                for v in &vals {
                    if let Some(p) = resolve_existing_path(pro_dir, v) {
                        if op == "-=" {
                            acc.headers.retain(|x| x != &p);
                        } else if !acc.headers.contains(&p) {
                            acc.headers.push(p);
                        }
                    }
                }
            }
            "INCLUDEPATH" | "DEPENDPATH" => {
                for v in &vals {
                    if let Some(p) = resolve_existing_path(pro_dir, v) {
                        if p.is_dir() {
                            if op == "-=" {
                                acc.include_dirs.retain(|x| x != &p);
                            } else if !acc.include_dirs.contains(&p) {
                                acc.include_dirs.push(p);
                            }
                        }
                    }
                }
            }
            "DEFINES" => {
                for v in &vals {
                    if let Some((k, dv)) = parse_define_token(v) {
                        if op == "-=" {
                            acc.defines.retain(|(ek, _)| ek != &k);
                        } else if !acc.defines.iter().any(|(ek, _)| ek == &k) {
                            acc.defines.push((k, dv));
                        }
                    }
                }
            }
            "QT" => {
                for v in &vals {
                    let mod_name = v.to_ascii_lowercase();
                    if op == "-=" {
                        acc.qt_modules.retain(|m| m != &mod_name);
                    } else if !acc.qt_modules.contains(&mod_name) {
                        acc.qt_modules.push(mod_name);
                    }
                }
            }
            "SUBDIRS" => {
                for v in &vals {
                    if op == "-=" {
                        raw_subdirs.retain(|x| x != v);
                    } else if !raw_subdirs.contains(v) {
                        raw_subdirs.push(v.clone());
                    }
                }
            }
            _ => {
                if op == "=" {
                    acc.vars.insert(var_name.to_string(), vals);
                } else if op == "+=" || op == "*=" {
                    acc.vars.entry(var_name.to_string()).or_default().extend(vals);
                }
            }
        }
    }

    for sub in raw_subdirs {
        let target_ref = subdir_overrides.get(&sub).cloned().unwrap_or(sub);
        if let Some(resolved) = resolve_existing_path(pro_dir, &target_ref) {
            if resolved.is_file() {
                if !acc.subdirs.contains(&resolved) {
                    acc.subdirs.push(resolved);
                }
            } else if resolved.is_dir() {
                let expected_name = resolved
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|n| format!("{}.pro", n));
                let candidate = expected_name
                    .as_deref()
                    .map(|n| resolved.join(n))
                    .filter(|p| p.is_file())
                    .or_else(|| {
                        fs::read_dir(&resolved).ok().and_then(|rd| {
                            rd.flatten()
                                .map(|e| e.path())
                                .find(|p| {
                                    p.extension()
                                        .and_then(|s| s.to_str())
                                        .map(|e| e.eq_ignore_ascii_case("pro"))
                                        .unwrap_or(false)
                                })
                        })
                    });
                if let Some(sub_pro) = candidate {
                    let sub_canon = fs::canonicalize(&sub_pro).unwrap_or(sub_pro);
                    if !acc.subdirs.contains(&sub_canon) {
                        acc.subdirs.push(sub_canon);
                    }
                }
            }
        }
    }
}

fn build_qmake_target_from_pro(root: &Path, pro_path: &Path) -> Option<(BuildTarget, Vec<PathBuf>)> {
    let mut acc = QmakeEvalAcc::default();
    parse_qmake_file_into(pro_path, &mut acc);

    if acc.template == "subdirs" && !acc.subdirs.is_empty() && acc.sources.is_empty() {
        let sub_list = acc.subdirs.clone();
        return Some((
            BuildTarget {
                name: String::new(),
                project_file: Some(pro_path.to_path_buf()),
                compiler_flavor: CompilerFlavor::Gcc,
                arch_bits: 64,
                target_abi: None,
                sources: Vec::new(),
                headers: Vec::new(),
                include_dirs: Vec::new(),
                defines: Vec::new(),
                excluded_files: Vec::new(),
                per_file_flags: HashMap::new(),
                msp_stack_bytes: None,
                msp_stack_source: None,
            },
            sub_list,
        ));
    }

    if acc.sources.is_empty() && acc.headers.is_empty() {
        return None;
    }

    // Add pro_dir and header parent dirs into include_dirs
    if let Some(pro_dir) = pro_path.parent() {
        let pd = fs::canonicalize(pro_dir).unwrap_or_else(|_| pro_dir.to_path_buf());
        if !acc.include_dirs.contains(&pd) {
            acc.include_dirs.push(pd);
        }
    }
    for h in &acc.headers {
        if let Some(hp) = h.parent() {
            let hc = fs::canonicalize(hp).unwrap_or_else(|_| hp.to_path_buf());
            if !acc.include_dirs.contains(&hc) {
                acc.include_dirs.push(hc);
            }
        }
    }
    for inc in infer_include_dirs_from_sources(root, &acc.sources, &acc.headers) {
        if !acc.include_dirs.contains(&inc) {
            acc.include_dirs.push(inc);
        }
    }

    // Standard Qt module defines
    for qt_mod in &acc.qt_modules {
        let def_name = format!("QT_{}_LIB", qt_mod.to_ascii_uppercase());
        if !acc.defines.iter().any(|(k, _)| k == &def_name) {
            acc.defines.push((def_name, Some("1".to_string())));
        }
    }

    let name = pro_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| format!("qmake ({})", s))
        .unwrap_or_else(|| "qmake".to_string());

    Some((
        BuildTarget {
            name,
            project_file: Some(pro_path.to_path_buf()),
            compiler_flavor: CompilerFlavor::Gcc,
            arch_bits: 64,
            target_abi: None,
            sources: acc.sources,
            headers: acc.headers,
            include_dirs: acc.include_dirs,
            defines: acc.defines,
            excluded_files: Vec::new(),
            per_file_flags: HashMap::new(),
            msp_stack_bytes: None,
            msp_stack_source: None,
        },
        acc.subdirs,
    ))
}

fn parse_qmake_project(root: &Path, pro_files: &[PathBuf]) -> Option<WorkspaceProjectModel> {
    let mut queue: std::collections::VecDeque<PathBuf> = pro_files.iter().cloned().collect();
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut targets: Vec<BuildTarget> = Vec::new();
    let mut all_sources: Vec<PathBuf> = Vec::new();
    let mut seen_src: HashSet<PathBuf> = HashSet::new();
    let mut all_headers: Vec<PathBuf> = Vec::new();
    let mut seen_hdr: HashSet<PathBuf> = HashSet::new();

    while let Some(pro) = queue.pop_front() {
        let canon = fs::canonicalize(&pro).unwrap_or(pro);
        if !visited.insert(canon.clone()) {
            continue;
        }
        if let Some((target, sub_pros)) = build_qmake_target_from_pro(root, &canon) {
            for sp in sub_pros {
                if !visited.contains(&sp) {
                    queue.push_back(sp);
                }
            }
            if !target.sources.is_empty() || !target.headers.is_empty() {
                for s in &target.sources {
                    if seen_src.insert(s.clone()) {
                        all_sources.push(s.clone());
                    }
                }
                for h in &target.headers {
                    if seen_hdr.insert(h.clone()) {
                        all_headers.push(h.clone());
                    }
                }
                targets.push(target);
            }
        }
    }

    if targets.is_empty() {
        return None;
    }

    let mut active_target_index = 0;
    if targets.len() > 1 {
        let mut merged_incs = Vec::new();
        let mut seen_inc = HashSet::new();
        let mut merged_defs = Vec::new();
        let mut seen_def = HashSet::new();
        for t in &targets {
            for inc in &t.include_dirs {
                if seen_inc.insert(inc.clone()) {
                    merged_incs.push(inc.clone());
                }
            }
            for (k, v) in &t.defines {
                if seen_def.insert(k.clone()) {
                    merged_defs.push((k.clone(), v.clone()));
                }
            }
        }
        active_target_index = targets.len();
        targets.push(BuildTarget {
            name: "qmake (All Subprojects)".to_string(),
            project_file: pro_files.first().cloned(),
            compiler_flavor: CompilerFlavor::Gcc,
            arch_bits: 64,
            target_abi: None,
            sources: all_sources.clone(),
            headers: all_headers.clone(),
            include_dirs: merged_incs,
            defines: merged_defs,
            excluded_files: Vec::new(),
            per_file_flags: HashMap::new(),
            msp_stack_bytes: None,
            msp_stack_source: None,
        });
    }

    Some(WorkspaceProjectModel {
        root_dir: root.to_path_buf(),
        domain_profile: DomainProfile::GeneralCcpp,
        source_kind: ProjectSourceKind::QmakePro,
        targets,
        active_target_index,
        all_source_files: all_sources,
        all_header_files: all_headers,
    })
}

// ============================================================================
// 2. Linux Kernel Kbuild / Makefile + .config / autoconf.h
// ============================================================================

fn try_parse_linux_kbuild(
    root: &Path,
    all_sources: &[PathBuf],
    all_headers: &[PathBuf],
) -> Option<WorkspaceProjectModel> {
    let kbuild_file = if root.join("Kbuild").is_file() {
        Some(root.join("Kbuild"))
    } else if root.join("Makefile").is_file() {
        let mk = read_text_auto(&root.join("Makefile"))?;
        if mk.contains("obj-m") || mk.contains("obj-y") || mk.contains("obj-$(") || mk.contains("KERNELDIR") {
            Some(root.join("Makefile"))
        } else {
            None
        }
    } else {
        None
    }?;

    let mut defines: Vec<(String, Option<String>)> = vec![("__KERNEL__".to_string(), None)];
    let mut seen_def: HashSet<String> = HashSet::from(["__KERNEL__".to_string()]);
    let mut enabled_configs: HashSet<String> = HashSet::new();

    // Load .config if present
    let dot_config = root.join(".config");
    let has_dot_config = dot_config.is_file();
    if has_dot_config {
        if let Some(cfg_txt) = read_text_auto(&dot_config) {
            for line in cfg_txt.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = t.split_once('=') {
                    let key = k.trim().to_string();
                    let val = v.trim();
                    if val == "y" || val == "m" {
                        enabled_configs.insert(key.clone());
                        if val == "m" && seen_def.insert(format!("{}_MODULE", key)) {
                            defines.push((format!("{}_MODULE", key), Some("1".to_string())));
                        }
                        if seen_def.insert(key.clone()) {
                            defines.push((key, Some("1".to_string())));
                        }
                    } else if seen_def.insert(key.clone()) {
                        defines.push((key, Some(val.trim_matches('"').to_string())));
                    }
                }
            }
        }
    }

    // Also parse include/generated/autoconf.h if present
    let autoconf = root.join("include/generated/autoconf.h");
    if autoconf.is_file() {
        if let Some(ac_txt) = read_text_auto(&autoconf) {
            let def_re = Regex::new(r"(?m)^\s*#\s*define\s+(CONFIG_[A-Za-z0-9_]+)(?:\s+(.+))?$").unwrap();
            for caps in def_re.captures_iter(&ac_txt) {
                let key = caps[1].to_string();
                let val = caps.get(2).map(|m| m.as_str().trim().to_string());
                enabled_configs.insert(key.clone());
                if seen_def.insert(key.clone()) {
                    defines.push((key, val));
                }
            }
        }
    }

    let mut vars: HashMap<String, Vec<String>> = HashMap::new();
    let mut include_dirs: Vec<PathBuf> = Vec::new();
    let mut seen_inc: HashSet<PathBuf> = HashSet::new();
    for cand_inc in [root.join("include"), root.join("arch/arm64/include"), root.join("arch/x86/include")] {
        if cand_inc.is_dir() && seen_inc.insert(cand_inc.clone()) {
            include_dirs.push(cand_inc);
        }
    }

    let mut obj_entries: Vec<(Option<String>, String)> = Vec::new();
    let mut kbuild_files = vec![kbuild_file.clone()];
    for entry in WalkDir::new(root)
        .max_depth(3)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || !is_ignored_dir_name(&e.file_name().to_string_lossy())
        })
        .flatten()
    {
        let fname = entry.file_name().to_string_lossy();
        if entry.file_type().is_file() && (fname == "Kbuild" || fname == "Makefile") {
            let p = entry.path().to_path_buf();
            if !kbuild_files.contains(&p) {
                kbuild_files.push(p);
            }
        }
    }

    let cfg_obj_re = Regex::new(r"^obj-\$\((CONFIG_[A-Za-z0-9_]+)\)$").unwrap();
    let inc_flag_re = Regex::new(r"-I\s*([^\s]+)").unwrap();
    let def_flag_re = Regex::new(r"-D\s*([A-Za-z0-9_]+(?:=[^\s]+)?)").unwrap();

    for kf in &kbuild_files {
        let Some(raw) = read_text_auto(kf) else {
            continue;
        };
        let joined = join_make_continuations(&raw);
        let kf_dir = kf.parent().unwrap_or(root);
        for line in joined.lines() {
            let t = line.split('#').next().unwrap_or("").trim();
            if t.is_empty() {
                continue;
            }
            let (lhs, op_append, rhs) = if let Some((l, r)) = t.split_once("+=") {
                (l.trim(), true, r.trim())
            } else if let Some((l, r)) = t.split_once(":=") {
                (l.trim(), false, r.trim())
            } else if let Some((l, r)) = t.split_once('=') {
                (l.trim(), false, r.trim())
            } else {
                continue;
            };

            if lhs.starts_with("ccflags") || lhs.starts_with("EXTRA_CFLAGS") {
                let expanded_rhs = rhs
                    .replace("$(src)", &normalize_slash(kf_dir))
                    .replace("$(srctree)", &normalize_slash(root));
                for caps in inc_flag_re.captures_iter(&expanded_rhs) {
                    if let Some(p) = resolve_existing_path(kf_dir, &caps[1]) {
                        if p.is_dir() && seen_inc.insert(p.clone()) {
                            include_dirs.push(p);
                        }
                    }
                }
                for caps in def_flag_re.captures_iter(&expanded_rhs) {
                    if let Some((k, v)) = parse_define_token(&caps[1]) {
                        if seen_def.insert(k.clone()) {
                            defines.push((k, v));
                        }
                    }
                }
                continue;
            }

            let tokens: Vec<String> = rhs.split_whitespace().map(|s| s.to_string()).collect();
            if lhs == "obj-y" || lhs == "obj-m" {
                for tok in tokens {
                    obj_entries.push((None, resolve_rel_obj(root, kf_dir, &tok)));
                }
            } else if let Some(caps) = cfg_obj_re.captures(lhs) {
                let cfg_name = caps[1].to_string();
                let active = !has_dot_config || enabled_configs.contains(&cfg_name);
                if active {
                    for tok in tokens {
                        obj_entries.push((Some(cfg_name.clone()), resolve_rel_obj(root, kf_dir, &tok)));
                    }
                }
            } else {
                let resolved_toks: Vec<String> = tokens
                    .into_iter()
                    .map(|tok| resolve_rel_obj(root, kf_dir, &tok))
                    .collect();
                let dir_key = format!("{}::{}", normalize_slash(kf_dir), lhs);
                let entry = vars.entry(dir_key).or_default();
                if !op_append {
                    entry.clear();
                }
                entry.extend(resolved_toks.iter().cloned());
                let flat_entry = vars.entry(lhs.to_string()).or_default();
                if !op_append {
                    flat_entry.clear();
                }
                flat_entry.extend(resolved_toks);
            }
        }
    }

    let mut target_sources = Vec::new();
    let mut seen_src = HashSet::new();
    for (_cfg, obj_tok) in obj_entries {
        if obj_tok.ends_with(".o") {
            let stem = obj_tok.trim_end_matches(".o");
            // Check composite module `<name>-objs` or `<name>-y` (prefer same-directory key first)
            let mut found_composite = false;
            let obj_dir = Path::new(&obj_tok)
                .parent()
                .map(|p| normalize_slash(&root.join(p)))
                .unwrap_or_else(|| normalize_slash(root));
            let stem_base = Path::new(stem)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(stem);
            for suffix in ["-objs", "-y"] {
                let dir_key = format!("{}::{}{}", obj_dir, stem_base, suffix);
                let flat_key = format!("{}{}", stem_base, suffix);
                if let Some(sub_objs) = vars.get(&dir_key).or_else(|| vars.get(&flat_key)) {
                    found_composite = true;
                    for sub in sub_objs {
                        push_c_from_obj(root, sub, &mut target_sources, &mut seen_src);
                    }
                }
            }
            if !found_composite {
                push_c_from_obj(root, &obj_tok, &mut target_sources, &mut seen_src);
            }
        }
    }

    if target_sources.is_empty() {
        target_sources = all_sources.to_vec();
    }
    if target_sources.is_empty() {
        return None;
    }

    let inferred = infer_include_dirs_from_sources(root, &target_sources, all_headers);
    for p in inferred {
        if seen_inc.insert(p.clone()) {
            include_dirs.push(p);
        }
    }

    let kbuild_arch_bits = if defines
        .iter()
        .any(|(k, _)| matches!(k.as_str(), "CONFIG_ARM" | "CONFIG_32BIT" | "CONFIG_X86_32" | "CONFIG_MIPS32" | "CONFIG_PPC32"))
        && !defines
            .iter()
            .any(|(k, _)| matches!(k.as_str(), "CONFIG_64BIT" | "CONFIG_ARM64" | "CONFIG_X86_64"))
    {
        32
    } else {
        64
    };

    Some(WorkspaceProjectModel {
        root_dir: root.to_path_buf(),
        domain_profile: DomainProfile::LinuxKernel,
        source_kind: ProjectSourceKind::LinuxKbuild,
        targets: vec![BuildTarget {
            name: if has_dot_config { "Kbuild (.config)" } else { "Kbuild (All Modules)" }.to_string(),
            project_file: Some(kbuild_file),
            compiler_flavor: CompilerFlavor::KernelGcc,
            arch_bits: kbuild_arch_bits,
            target_abi: None,
            sources: target_sources,
            headers: Vec::new(),
            include_dirs,
            defines,
            excluded_files: Vec::new(),
            per_file_flags: HashMap::new(),
            msp_stack_bytes: None,
            msp_stack_source: None,
        }],
        active_target_index: 0,
        all_source_files: all_sources.to_vec(),
        all_header_files: all_headers.to_vec(),
    })
}

fn resolve_rel_obj(root: &Path, kf_dir: &Path, tok: &str) -> String {
    let p = kf_dir.join(tok);
    if let Ok(rel) = p.strip_prefix(root) {
        normalize_slash(rel)
    } else {
        tok.to_string()
    }
}

fn push_c_from_obj(root: &Path, obj: &str, out: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>) {
    let base = obj.trim_end_matches(".o");
    for ext in ["c", "cpp", "cc"] {
        let cand = root.join(format!("{}.{}", base, ext));
        if let Ok(canon) = fs::canonicalize(&cand) {
            if seen.insert(canon.clone()) {
                out.push(canon);
            }
            return;
        }
    }
}

// ============================================================================
// 3. Keil MDK (.uvprojx / .uvproj)
// ============================================================================

fn find_file_with_exts(root: &Path, exts: &[&str], max_depth: usize) -> Option<PathBuf> {
    let mut matches: Vec<PathBuf> = Vec::new();
    for entry in WalkDir::new(root)
        .max_depth(max_depth)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || !is_ignored_dir_name(&e.file_name().to_string_lossy())
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if exts.contains(&ext.as_str()) {
            matches.push(entry.path().to_path_buf());
        }
    }
    matches.sort();
    matches.into_iter().next()
}

fn first_child_text<'a>(node: roxmltree::Node<'a, 'a>, tag: &str) -> Option<&'a str> {
    node.children()
        .find(|n| n.is_element() && n.tag_name().name() == tag)
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn find_descendant<'a>(
    node: roxmltree::Node<'a, 'a>,
    path: &[&str],
) -> Option<roxmltree::Node<'a, 'a>> {
    let mut cur = node;
    for &seg in path {
        cur = cur
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == seg)?;
    }
    Some(cur)
}

fn is_keil_excluded(option_parent: roxmltree::Node, option_tag: &str) -> bool {
    if let Some(inc) = find_descendant(option_parent, &[option_tag, "CommonProperty", "IncludeInBuild"]) {
        if let Some(txt) = inc.text().map(str::trim) {
            return txt == "0";
        }
    }
    false
}

fn parse_keil_uvproj(
    root: &Path,
    proj_file: &Path,
) -> Option<WorkspaceProjectModel> {
    let xml = read_text_auto(proj_file)?;
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let proj_dir = proj_file.parent().unwrap_or(root);
    let mut targets = Vec::new();

    for target_node in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "Target")
    {
        let target_name = first_child_text(target_node, "TargetName")
            .unwrap_or("Target 1")
            .to_string();
        let uac6 = find_descendant(target_node, &["TargetOption", "TargetCommonOption", "uAC6"])
            .and_then(|n| n.text())
            .map(str::trim)
            .unwrap_or("0");
        let pcc = find_descendant(target_node, &["TargetOption", "TargetCommonOption", "pCCUsed"])
            .and_then(|n| n.text())
            .map(str::trim)
            .unwrap_or("");
        let flavor = if uac6 == "1" || pcc.to_ascii_uppercase().contains("ARMCLANG") {
            CompilerFlavor::Armclang
        } else {
            CompilerFlavor::Armcc
        };

        let mut include_dirs = Vec::new();
        let mut seen_inc = HashSet::new();
        let mut defines = Vec::new();
        let mut seen_def = HashSet::new();
        let mut per_file_flags: HashMap<PathBuf, Vec<String>> = HashMap::new();
        let mut target_misc_flags: Vec<String> = Vec::new();

        let is_c51 = find_descendant(target_node, &["TargetOption", "Target51"]).is_some()
            || find_descendant(target_node, &["TargetOption", "Target251"]).is_some();
        let target_arch_bits: u8 = if is_c51 { 16 } else { 32 };

        let parse_keil_various = |vc: roxmltree::Node,
                                  inc_out: &mut Vec<PathBuf>,
                                  seen_i: &mut HashSet<PathBuf>,
                                  def_out: &mut Vec<(String, Option<String>)>,
                                  seen_d: &mut HashSet<String>,
                                  misc_out: &mut Vec<String>| {
            if let Some(inc_txt) = first_child_text(vc, "IncludePath") {
                for raw in inc_txt.split(';') {
                    if let Some(p) = resolve_existing_path(proj_dir, raw) {
                        if p.is_dir() && seen_i.insert(p.clone()) {
                            inc_out.push(p);
                        }
                    }
                }
            }
            if let Some(def_txt) = first_child_text(vc, "Define") {
                for raw in def_txt.split([',', ';', ' ']) {
                    if let Some((k, v)) = parse_define_token(raw) {
                        if seen_d.insert(k.clone()) {
                            def_out.push((k, v));
                        }
                    }
                }
            }
            if let Some(misc_txt) = first_child_text(vc, "MiscControls") {
                let toks = shell_split(misc_txt);
                let mut ti = 0usize;
                while ti < toks.len() {
                    let tok = &toks[ti];
                    if tok == "-D" && ti + 1 < toks.len() {
                        if let Some((k, v)) = parse_define_token(&toks[ti + 1]) {
                            if seen_d.insert(k.clone()) {
                                def_out.push((k, v));
                            }
                        }
                        ti += 2;
                        continue;
                    } else if let Some(rest) = tok.strip_prefix("-D") {
                        if let Some((k, v)) = parse_define_token(rest) {
                            if seen_d.insert(k.clone()) {
                                def_out.push((k, v));
                            }
                        }
                    } else if tok == "-I" && ti + 1 < toks.len() {
                        if let Some(p) = resolve_existing_path(proj_dir, &toks[ti + 1]) {
                            if p.is_dir() && seen_i.insert(p.clone()) {
                                inc_out.push(p);
                            }
                        }
                        ti += 2;
                        continue;
                    } else if let Some(rest) = tok.strip_prefix("-I") {
                        if let Some(p) = resolve_existing_path(proj_dir, rest) {
                            if p.is_dir() && seen_i.insert(p.clone()) {
                                inc_out.push(p);
                            }
                        }
                    } else if (tok == "--include" || tok == "-include") && ti + 1 < toks.len() {
                        if let Some(p) = resolve_existing_path(proj_dir, &toks[ti + 1]) {
                            misc_out.push(format!("-include={}", normalize_slash(&p)));
                        }
                        ti += 2;
                        continue;
                    } else if let Some(rest) = tok
                        .strip_prefix("--include=")
                        .or_else(|| tok.strip_prefix("-include="))
                    {
                        if let Some(p) = resolve_existing_path(proj_dir, rest) {
                            misc_out.push(format!("-include={}", normalize_slash(&p)));
                        }
                    }
                    ti += 1;
                }
            }
        };

        if let Some(vc) = find_descendant(
            target_node,
            &["TargetOption", "TargetArmAds", "Cads", "VariousControls"],
        )
        .or_else(|| {
            find_descendant(
                target_node,
                &["TargetOption", "Target51", "C51", "VariousControls"],
            )
        }) {
            parse_keil_various(
                vc,
                &mut include_dirs,
                &mut seen_inc,
                &mut defines,
                &mut seen_def,
                &mut target_misc_flags,
            );
        }

        let mut sources = Vec::new();
        let mut seen_src = HashSet::new();
        let mut headers = Vec::new();
        let mut seen_hdr = HashSet::new();
        let mut excluded_files = Vec::new();
        let mut seen_exc = HashSet::new();

        if let Some(groups_node) = find_descendant(target_node, &["Groups"]) {
            for grp in groups_node
                .children()
                .filter(|n| n.is_element() && n.tag_name().name() == "Group")
            {
                let grp_excluded = is_keil_excluded(grp, "GroupOption");
                let mut grp_defs = Vec::new();
                let mut grp_seen_d = HashSet::new();
                let mut grp_misc = Vec::new();
                if let Some(gvc) = find_descendant(
                    grp,
                    &["GroupOption", "GroupArmAds", "Cads", "VariousControls"],
                ) {
                    parse_keil_various(
                        gvc,
                        &mut include_dirs,
                        &mut seen_inc,
                        &mut grp_defs,
                        &mut grp_seen_d,
                        &mut grp_misc,
                    );
                }
                if let Some(files_node) = find_descendant(grp, &["Files"]) {
                    for fnode in files_node
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "File")
                    {
                        let file_excluded = grp_excluded || is_keil_excluded(fnode, "FileOption");
                        if let Some(fpath_raw) = first_child_text(fnode, "FilePath") {
                            if let Some(p) = resolve_existing_path(proj_dir, fpath_raw) {
                                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                                if file_excluded {
                                    if seen_exc.insert(p.clone()) {
                                        excluded_files.push(p);
                                    }
                                } else if is_header_ext(ext) {
                                    if seen_hdr.insert(p.clone()) {
                                        headers.push(p);
                                    }
                                } else if is_source_ext(ext) && seen_src.insert(p.clone()) {
                                    let mut f_flags = target_misc_flags.clone();
                                    for (k, v) in &grp_defs {
                                        f_flags.push(match v {
                                            Some(val) => format!("-D{}={}", k, val),
                                            None => format!("-D{}", k),
                                        });
                                    }
                                    f_flags.extend(grp_misc.iter().cloned());
                                    if let Some(fvc) = find_descendant(
                                        fnode,
                                        &["FileOption", "FileArmAds", "Cads", "VariousControls"],
                                    ) {
                                        let mut f_defs = Vec::new();
                                        let mut f_seen_d = HashSet::new();
                                        let mut f_misc = Vec::new();
                                        parse_keil_various(
                                            fvc,
                                            &mut include_dirs,
                                            &mut seen_inc,
                                            &mut f_defs,
                                            &mut f_seen_d,
                                            &mut f_misc,
                                        );
                                        for (k, v) in f_defs {
                                            f_flags.push(match v {
                                                Some(val) => format!("-D{}={}", k, val),
                                                None => format!("-D{}", k),
                                            });
                                        }
                                        f_flags.extend(f_misc);
                                    }
                                    if !f_flags.is_empty() {
                                        per_file_flags.insert(p.clone(), f_flags);
                                    }
                                    sources.push(p);
                                }
                            }
                        }
                    }
                }
            }
        }

        if !sources.is_empty() {
            targets.push(BuildTarget {
                name: target_name,
                project_file: Some(proj_file.to_path_buf()),
                compiler_flavor: flavor,
                arch_bits: target_arch_bits,
                target_abi: None,
                sources,
                headers,
                include_dirs,
                defines,
                excluded_files,
                per_file_flags,
                msp_stack_bytes: None,
                msp_stack_source: None,
            });
        }
    }

    if targets.is_empty() {
        return None;
    }

    let mut all_source_files = Vec::new();
    let mut seen_all_src = HashSet::new();
    let mut all_header_files = Vec::new();
    let mut seen_all_hdr = HashSet::new();
    for t in &targets {
        for s in &t.sources {
            if seen_all_src.insert(s.clone()) {
                all_source_files.push(s.clone());
            }
        }
        for h in &t.headers {
            if seen_all_hdr.insert(h.clone()) {
                all_header_files.push(h.clone());
            }
        }
    }

    Some(WorkspaceProjectModel {
        root_dir: root.to_path_buf(),
        domain_profile: DomainProfile::EmbeddedMcu,
        source_kind: ProjectSourceKind::KeilUvprojx,
        targets,
        active_target_index: 0,
        all_source_files,
        all_header_files,
    })
}

// ============================================================================
// 4. IAR (.eww / .ewp)
// ============================================================================

fn try_parse_iar(root: &Path) -> Option<WorkspaceProjectModel> {
    let mut ewp_files = Vec::new();
    let mut eww_ws_dir: Option<PathBuf> = None;
    if let Some(eww) = find_file_with_exts(root, &["eww"], 3) {
        if let Some(xml) = read_text_auto(&eww) {
            if let Ok(doc) = roxmltree::Document::parse(&xml) {
                let ws_dir = eww.parent().unwrap_or(root).to_path_buf();
                eww_ws_dir = Some(ws_dir.clone());
                for n in doc
                    .descendants()
                    .filter(|n| n.is_element() && n.tag_name().name() == "path")
                {
                    if let Some(raw) = n.text() {
                        let clean = raw.replace("$WS_DIR$", ".");
                        if let Some(p) = resolve_existing_path(&ws_dir, &clean) {
                            if p.extension().and_then(|s| s.to_str()) == Some("ewp")
                                && !ewp_files.contains(&p)
                            {
                                ewp_files.push(p);
                            }
                        }
                    }
                }
            }
        }
    }
    if ewp_files.is_empty() {
        if let Some(ewp) = find_file_with_exts(root, &["ewp"], 3) {
            ewp_files.push(ewp);
        }
    }
    if ewp_files.is_empty() {
        return None;
    }

    let ws_dir_str = normalize_slash(eww_ws_dir.as_deref().unwrap_or(root));
    let multi_ewp = ewp_files.len() > 1;
    let mut cfg_targets = Vec::new();
    for ewp in ewp_files {
        let Some(xml) = read_text_auto(&ewp) else {
            continue;
        };
        let Ok(doc) = roxmltree::Document::parse(&xml) else {
            continue;
        };
        let proj_dir = ewp.parent().unwrap_or(root);
        let ewp_stem = ewp
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("IAR");

        let expand_iar_path = |raw: &str| -> String {
            raw.replace("$PROJ_DIR$", ".")
                .replace("$WS_DIR$", &ws_dir_str)
        };

        for cfg in doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "configuration")
        {
            let Some(cfg_name) = first_child_text(cfg, "name") else {
                continue;
            };
            if cfg.parent().map(|p| p.tag_name().name()) != Some("project") {
                continue;
            }
            let toolchain = first_child_text(cfg, "toolchain")
                .unwrap_or("ARM")
                .to_ascii_uppercase();
            let (flavor, arch_bits) = if toolchain.contains("RL78") {
                (CompilerFlavor::IarRl78, 16)
            } else {
                (CompilerFlavor::IarArm, 32)
            };

            let mut include_dirs = Vec::new();
            let mut seen_inc = HashSet::new();
            let mut defines = Vec::new();
            let mut seen_def = HashSet::new();
            let mut extra_preinc: Vec<String> = Vec::new();

            for opt in cfg
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "option")
            {
                let opt_name = first_child_text(opt, "name").unwrap_or("");
                if matches!(opt_name, "CCIncludePath2" | "CCIncludePath") {
                    for st in opt
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "state")
                    {
                        if let Some(raw) = st.text() {
                            let clean = expand_iar_path(raw);
                            if let Some(p) = resolve_existing_path(proj_dir, &clean) {
                                if p.is_dir() && seen_inc.insert(p.clone()) {
                                    include_dirs.push(p);
                                }
                            }
                        }
                    }
                } else if matches!(opt_name, "CCDefines" | "CCDefines2") {
                    for st in opt
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "state")
                    {
                        if let Some(raw) = st.text() {
                            if let Some((k, v)) = parse_define_token(raw) {
                                if seen_def.insert(k.clone()) {
                                    defines.push((k, v));
                                }
                            }
                        }
                    }
                } else if opt_name == "CCPreInclude" {
                    for st in opt
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "state")
                    {
                        if let Some(raw) = st.text() {
                            let clean = expand_iar_path(raw);
                            if let Some(p) = resolve_existing_path(proj_dir, &clean) {
                                extra_preinc.push(format!("-include={}", normalize_slash(&p)));
                            }
                        }
                    }
                } else if opt_name == "IExtraOptions" {
                    for st in opt
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "state")
                    {
                        if let Some(raw) = st.text() {
                            for tok in shell_split(&expand_iar_path(raw)) {
                                if let Some(rest) = tok.strip_prefix("-D") {
                                    if let Some((k, v)) = parse_define_token(rest) {
                                        if seen_def.insert(k.clone()) {
                                            defines.push((k, v));
                                        }
                                    }
                                } else if let Some(rest) = tok.strip_prefix("-I") {
                                    if let Some(p) = resolve_existing_path(proj_dir, rest) {
                                        if p.is_dir() && seen_inc.insert(p.clone()) {
                                            include_dirs.push(p);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let mut sources = Vec::new();
            let mut seen_src = HashSet::new();
            let mut headers = Vec::new();
            let mut seen_hdr = HashSet::new();
            let mut excluded_files = Vec::new();
            let mut per_file_flags: HashMap<PathBuf, Vec<String>> = HashMap::new();
            for fnode in doc
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "file")
            {
                let Some(raw_name) = first_child_text(fnode, "name") else {
                    continue;
                };
                let clean = expand_iar_path(raw_name);
                let Some(p) = resolve_existing_path(proj_dir, &clean) else {
                    continue;
                };
                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                let node_or_group_excluded = |el: roxmltree::Node| -> bool {
                    el.children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "excluded")
                        .flat_map(|ex| ex.children())
                        .any(|c| c.text().map(str::trim) == Some(cfg_name))
                };
                let is_excl = node_or_group_excluded(fnode)
                    || fnode
                        .ancestors()
                        .filter(|a| a.is_element() && a.tag_name().name() == "group")
                        .any(node_or_group_excluded);
                if is_excl {
                    excluded_files.push(p);
                } else if is_header_ext(ext) {
                    if seen_hdr.insert(p.clone()) {
                        headers.push(p);
                    }
                } else if is_source_ext(ext) && seen_src.insert(p.clone()) {
                    if !extra_preinc.is_empty() {
                        per_file_flags.insert(p.clone(), extra_preinc.clone());
                    }
                    sources.push(p);
                }
            }

            if !sources.is_empty() {
                let tname = if multi_ewp {
                    format!("{}:{}", ewp_stem, cfg_name)
                } else {
                    cfg_name.to_string()
                };
                cfg_targets.push(BuildTarget {
                    name: tname,
                    project_file: Some(ewp.clone()),
                    compiler_flavor: flavor,
                    arch_bits,
                    target_abi: None,
                    sources,
                    headers,
                    include_dirs,
                    defines,
                    excluded_files,
                    per_file_flags,
                    msp_stack_bytes: None,
                    msp_stack_source: None,
                });
            }
        }
    }

    if cfg_targets.is_empty() {
        return None;
    }

    let mut all_source_files = Vec::new();
    let mut seen_all_src = HashSet::new();
    let mut all_header_files = Vec::new();
    let mut seen_all_hdr = HashSet::new();
    for t in &cfg_targets {
        for s in &t.sources {
            if seen_all_src.insert(s.clone()) {
                all_source_files.push(s.clone());
            }
        }
        for h in &t.headers {
            if seen_all_hdr.insert(h.clone()) {
                all_header_files.push(h.clone());
            }
        }
    }

    Some(WorkspaceProjectModel {
        root_dir: root.to_path_buf(),
        domain_profile: DomainProfile::EmbeddedMcu,
        source_kind: ProjectSourceKind::IarEwp,
        targets: cfg_targets,
        active_target_index: 0,
        all_source_files,
        all_header_files,
    })
}

// ============================================================================
// 5. EIDE (.eide/eide.yml)
// ============================================================================

fn parse_eide_yml(
    root: &Path,
    eide_path: &Path,
    all_sources: &[PathBuf],
    all_headers: &[PathBuf],
) -> Option<WorkspaceProjectModel> {
    let text = read_text_auto(eide_path)?;
    let doc: serde_yaml::Value = serde_yaml::from_str(&text).ok()?;
    let target_name = doc
        .get("target")
        .and_then(|v| v.as_str())
        .unwrap_or("EIDE Target")
        .to_string();

    let mut include_dirs = Vec::new();
    let mut seen_inc = HashSet::new();
    let mut defines = Vec::new();
    let mut seen_def = HashSet::new();

    if let Some(dep) = doc.get("dependenceList") {
        if let Some(arr) = dep.as_sequence() {
            for item in arr {
                if let Some(incs) = item.get("incList").and_then(|v| v.as_sequence()) {
                    for inc in incs {
                        if let Some(s) = inc.as_str() {
                            if let Some(p) = resolve_existing_path(root, s) {
                                if p.is_dir() && seen_inc.insert(p.clone()) {
                                    include_dirs.push(p);
                                }
                            }
                        }
                    }
                }
                if let Some(defs) = item.get("defineList").and_then(|v| v.as_sequence()) {
                    for d in defs {
                        if let Some(s) = d.as_str() {
                            if let Some((k, v)) = parse_define_token(s) {
                                if seen_def.insert(k.clone()) {
                                    defines.push((k, v));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(targets_map) = doc.get("targets").and_then(|v| v.as_mapping()) {
        if let Some(t_val) = targets_map.get(&serde_yaml::Value::String(target_name.clone())) {
            if let Some(cpp) = t_val.get("cppPreprocessAttrs") {
                if let Some(incs) = cpp.get("incList").and_then(|v| v.as_sequence()) {
                    for inc in incs {
                        if let Some(s) = inc.as_str() {
                            if let Some(p) = resolve_existing_path(root, s) {
                                if p.is_dir() && seen_inc.insert(p.clone()) {
                                    include_dirs.push(p);
                                }
                            }
                        }
                    }
                }
                if let Some(defs) = cpp.get("defineList").and_then(|v| v.as_sequence()) {
                    for d in defs {
                        if let Some(s) = d.as_str() {
                            if let Some((k, v)) = parse_define_token(s) {
                                if seen_def.insert(k.clone()) {
                                    defines.push((k, v));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut excluded_files = Vec::new();
    if let Some(exc) = doc.get("excludeList").and_then(|v| v.as_sequence()) {
        for item in exc {
            if let Some(s) = item.as_str() {
                if let Some(p) = resolve_existing_path(root, s) {
                    excluded_files.push(p);
                }
            }
        }
    }

    let exc_set: HashSet<PathBuf> = excluded_files.iter().cloned().collect();
    let sources: Vec<PathBuf> = all_sources
        .iter()
        .filter(|p| !exc_set.contains(*p))
        .cloned()
        .collect();

    if include_dirs.is_empty() {
        include_dirs = infer_include_dirs_from_sources(root, &sources, all_headers);
    }

    Some(WorkspaceProjectModel {
        root_dir: root.to_path_buf(),
        domain_profile: DomainProfile::EmbeddedMcu,
        source_kind: ProjectSourceKind::EideYml,
        targets: vec![BuildTarget {
            name: target_name,
            project_file: Some(eide_path.to_path_buf()),
            compiler_flavor: CompilerFlavor::Gcc,
            arch_bits: 32,
            target_abi: None,
            sources,
            headers: Vec::new(),
            include_dirs,
            defines,
            excluded_files,
            per_file_flags: HashMap::new(),
            msp_stack_bytes: None,
            msp_stack_source: None,
        }],
        active_target_index: 0,
        all_source_files: all_sources.to_vec(),
        all_header_files: all_headers.to_vec(),
    })
}

// ============================================================================
// 6. Static CMakeLists.txt Parser (0 cmake binary invocation)
// ============================================================================

fn parse_cmake_static(
    root: &Path,
    all_sources: &[PathBuf],
    all_headers: &[PathBuf],
) -> Option<WorkspaceProjectModel> {
    let cmake_files: Vec<PathBuf> = WalkDir::new(root)
        .max_depth(3)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || !is_ignored_dir_name(&e.file_name().to_string_lossy())
        })
        .flatten()
        .filter(|e| e.file_type().is_file() && e.file_name().to_string_lossy() == "CMakeLists.txt")
        .map(|e| e.path().to_path_buf())
        .collect();

    if cmake_files.is_empty() {
        return None;
    }

    let inc_cmd_re = Regex::new(
        r"(?is)(target_include_directories|include_directories)\s*\(([^)]*)\)",
    )
    .unwrap();
    let idf_inc_re =
        Regex::new(r"(?is)idf_component_register\s*\(([^)]*)\)").unwrap();
    let def_cmd_re = Regex::new(
        r"(?is)(target_compile_definitions|add_compile_definitions|add_definitions)\s*\(([^)]*)\)",
    )
    .unwrap();

    let mut include_dirs = Vec::new();
    let mut seen_inc = HashSet::new();
    let mut defines = Vec::new();
    let mut seen_def = HashSet::new();

    for cf in &cmake_files {
        let Some(raw_txt) = read_text_auto(cf) else {
            continue;
        };
        // Strip `#` line comments so commented-out flags are ignored
        let txt: String = raw_txt
            .lines()
            .map(|l| l.split('#').next().unwrap_or(l))
            .collect::<Vec<_>>()
            .join("\n");
        let cf_dir = cf.parent().unwrap_or(root);
        for caps in inc_cmd_re.captures_iter(&txt) {
            let is_target_cmd = caps[1].eq_ignore_ascii_case("target_include_directories");
            let mut toks = caps[2].split_whitespace();
            if is_target_cmd {
                let _ = toks.next(); // skip <target> name
            }
            for raw in toks {
                if matches!(
                    raw,
                    "PUBLIC" | "PRIVATE" | "INTERFACE" | "SYSTEM" | "BEFORE" | "AFTER"
                ) {
                    continue;
                }
                let clean = raw
                    .trim_matches('"')
                    .replace("${CMAKE_CURRENT_SOURCE_DIR}", ".")
                    .replace("${CMAKE_CURRENT_LIST_DIR}", ".")
                    .replace("${CMAKE_SOURCE_DIR}", &normalize_slash(root))
                    .replace("${PROJECT_SOURCE_DIR}", &normalize_slash(root));
                if clean.contains('$') {
                    continue;
                }
                if let Some(p) = resolve_existing_path(cf_dir, &clean) {
                    if p.is_dir() && seen_inc.insert(p.clone()) {
                        include_dirs.push(p);
                    }
                }
            }
        }
        for caps in idf_inc_re.captures_iter(&txt) {
            let mut in_inc_section = false;
            for raw in caps[1].split_whitespace() {
                if matches!(raw, "INCLUDE_DIRS" | "PRIV_INCLUDE_DIRS") {
                    in_inc_section = true;
                    continue;
                }
                if matches!(
                    raw,
                    "SRCS"
                        | "SRC_DIRS"
                        | "EXCLUDE_SRCS"
                        | "REQUIRES"
                        | "PRIV_REQUIRES"
                        | "EMBED_FILES"
                        | "EMBED_TXTFILES"
                        | "LDFRAGMENTS"
                        | "KCONFIG"
                        | "KCONFIG_PROJBUILD"
                ) {
                    in_inc_section = false;
                    continue;
                }
                if !in_inc_section {
                    continue;
                }
                let clean = raw.trim_matches('"');
                if let Some(p) = resolve_existing_path(cf_dir, clean) {
                    if p.is_dir() && seen_inc.insert(p.clone()) {
                        include_dirs.push(p);
                    }
                }
            }
        }
        for caps in def_cmd_re.captures_iter(&txt) {
            let is_target_cmd = caps[1].eq_ignore_ascii_case("target_compile_definitions");
            let mut toks = caps[2].split_whitespace();
            if is_target_cmd {
                let _ = toks.next(); // skip <target> name so it is never injected as `-D<target>`
            }
            for raw in toks {
                if matches!(raw, "PUBLIC" | "PRIVATE" | "INTERFACE") {
                    continue;
                }
                if raw.starts_with('$') || raw.ends_with(".c") || raw.ends_with(".cpp") {
                    continue;
                }
                if let Some((k, v)) = parse_define_token(raw) {
                    if seen_def.insert(k.clone()) {
                        defines.push((k, v));
                    }
                }
            }
        }
    }

    // Auto-load ESP-IDF `sdkconfig` / Zephyr `prj.conf` / generated `autoconf.h` CONFIG_* defines
    for cfg_rel in ["sdkconfig", "prj.conf", "build/zephyr/.config"] {
        let p = root.join(cfg_rel);
        if let Some(txt) = read_text_auto(&p) {
            for line in txt.lines() {
                let t = line.trim();
                if t.starts_with("CONFIG_") {
                    if let Some((k, v)) = t.split_once('=') {
                        let key = k.trim();
                        let val = v.trim();
                        if val == "n" {
                            continue;
                        }
                        if seen_def.insert(key.to_string()) {
                            let mapped = if val == "y" {
                                Some("1".to_string())
                            } else {
                                Some(val.to_string())
                            };
                            defines.push((key.to_string(), mapped));
                        }
                    }
                }
            }
        }
    }
    for gen_hdr in [
        "build/config/sdkconfig.h",
        "build/zephyr/include/generated/autoconf.h",
    ] {
        let p = root.join(gen_hdr);
        if let Some(parent) = p.parent() {
            if parent.is_dir() && seen_inc.insert(parent.to_path_buf()) {
                include_dirs.push(parent.to_path_buf());
            }
        }
    }

    for p in infer_include_dirs_from_sources(root, all_sources, all_headers) {
        if seen_inc.insert(p.clone()) {
            include_dirs.push(p);
        }
    }

    let domain = infer_domain_from_paths_and_files(root, all_sources, all_headers);
    let arch_bits = if domain == DomainProfile::EmbeddedMcu { 32 } else { 64 };

    Some(WorkspaceProjectModel {
        root_dir: root.to_path_buf(),
        domain_profile: domain,
        source_kind: ProjectSourceKind::CmakeStatic,
        targets: vec![BuildTarget {
            name: "CMake (Static)".to_string(),
            project_file: Some(root.join("CMakeLists.txt")),
            compiler_flavor: CompilerFlavor::Gcc,
            arch_bits,
            target_abi: None,
            sources: all_sources.to_vec(),
            headers: Vec::new(),
            include_dirs,
            defines,
            excluded_files: Vec::new(),
            per_file_flags: HashMap::new(),
            msp_stack_bytes: None,
            msp_stack_source: None,
        }],
        active_target_index: 0,
        all_source_files: all_sources.to_vec(),
        all_header_files: all_headers.to_vec(),
    })
}

// ============================================================================
// 7. Generic Static Makefile & .vscode/c_cpp_properties.json
// ============================================================================

fn find_makefile(root: &Path) -> Option<PathBuf> {
    for name in ["Makefile", "makefile", "GNUmakefile"] {
        let p = root.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn join_make_continuations(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut buf = String::new();
    for line in raw.lines() {
        let trimmed_end = line.trim_end_matches('\r');
        if let Some(without_bs) = trimmed_end.strip_suffix('\\') {
            buf.push_str(without_bs);
            buf.push(' ');
        } else {
            buf.push_str(trimmed_end);
            out.push_str(&buf);
            out.push('\n');
            buf.clear();
        }
    }
    if !buf.is_empty() {
        out.push_str(&buf);
    }
    out
}

fn parse_makefile_static(
    root: &Path,
    makefile_path: &Path,
    scanned: &mut Option<(Vec<PathBuf>, Vec<PathBuf>)>,
) -> Option<WorkspaceProjectModel> {
    let raw = read_text_auto(makefile_path)?;
    let mut joined = join_make_continuations(&raw);
    let mf_dir = makefile_path.parent().unwrap_or(root);
    // Shallow `include *.mk` expansion (1 level)
    let mut included_extra = String::new();
    for line in joined.lines() {
        let t = line.split('#').next().unwrap_or("").trim();
        if let Some(rest) = t
            .strip_prefix("include ")
            .or_else(|| t.strip_prefix("-include "))
            .or_else(|| t.strip_prefix("sinclude "))
        {
            for tok in rest.split_whitespace() {
                if tok.contains('$') || tok.contains('*') {
                    continue;
                }
                if let Some(inc_p) = resolve_existing_path(mf_dir, tok) {
                    if let Some(inc_txt) = read_text_auto(&inc_p) {
                        included_extra.push('\n');
                        included_extra.push_str(&join_make_continuations(&inc_txt));
                    }
                }
            }
        }
    }
    if !included_extra.is_empty() {
        joined.push_str(&included_extra);
    }
    let mut vars: HashMap<String, String> = HashMap::new();

    for line in joined.lines() {
        let t = line.split('#').next().unwrap_or("").trim();
        if t.is_empty() {
            continue;
        }
        let (lhs, mode, rhs) = if let Some((l, r)) = t.split_once("+=") {
            (l.trim(), 1u8, r.trim())
        } else if let Some((l, r)) = t.split_once("?=") {
            (l.trim(), 2u8, r.trim())
        } else if let Some((l, r)) = t.split_once(":=") {
            (l.trim(), 0u8, r.trim())
        } else if let Some((l, r)) = t.split_once('=') {
            (l.trim(), 0u8, r.trim())
        } else {
            continue;
        };
        if lhs.is_empty() || !lhs.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        match mode {
            1 => {
                let e = vars.entry(lhs.to_string()).or_default();
                if !e.is_empty() {
                    e.push(' ');
                }
                e.push_str(rhs);
            }
            2 => {
                vars.entry(lhs.to_string()).or_insert_with(|| rhs.to_string());
            }
            _ => {
                vars.insert(lhs.to_string(), rhs.to_string());
            }
        }
    }

    let expand_make_vars = |input: &str| -> String {
        let mut cur = input.to_string();
        for _ in 0..4 {
            let mut changed = false;
            let mut next = String::with_capacity(cur.len());
            let bytes = cur.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'$' && i + 1 < bytes.len() && (bytes[i + 1] == b'(' || bytes[i + 1] == b'{') {
                    let close = if bytes[i + 1] == b'(' { b')' } else { b'}' };
                    if let Some(rel_end) = cur[i + 2..].find(close as char) {
                        let vname = cur[i + 2..i + 2 + rel_end].trim();
                        if let Some(val) = vars.get(vname) {
                            next.push_str(val);
                            changed = true;
                            i = i + 2 + rel_end + 1;
                            continue;
                        }
                    }
                }
                if let Some(ch) = cur[i..].chars().next() {
                    next.push(ch);
                    i += ch.len_utf8();
                } else {
                    break;
                }
            }
            cur = next;
            if !changed {
                break;
            }
        }
        cur
    };

    let mut sources = Vec::new();
    let mut seen_src = HashSet::new();
    for var_key in ["C_SOURCES", "SRCS", "SOURCES", "CSRC", "CXX_SOURCES"] {
        if let Some(val) = vars.get(var_key) {
            let expanded = expand_make_vars(val);
            for tok in expanded.split_whitespace() {
                if let Some(p) = resolve_existing_path(root, tok) {
                    if seen_src.insert(p.clone()) {
                        sources.push(p);
                    }
                }
            }
        }
    }

    let mut include_dirs = Vec::new();
    let mut seen_inc = HashSet::new();
    let mut defines = Vec::new();
    let mut seen_def = HashSet::new();
    for var_key in ["C_INCLUDES", "INCLUDES", "INC", "CFLAGS", "CXXFLAGS", "C_DEFS", "DEFS", "CPPFLAGS"] {
        if let Some(val) = vars.get(var_key) {
            let expanded = expand_make_vars(val);
            let toks: Vec<&str> = expanded.split_whitespace().collect();
            let mut ti = 0usize;
            while ti < toks.len() {
                let tok = toks[ti];
                if tok == "-I" && ti + 1 < toks.len() {
                    if let Some(p) = resolve_existing_path(root, toks[ti + 1]) {
                        if p.is_dir() && seen_inc.insert(p.clone()) {
                            include_dirs.push(p);
                        }
                    }
                    ti += 2;
                    continue;
                } else if let Some(rest) = tok.strip_prefix("-I") {
                    if let Some(p) = resolve_existing_path(root, rest) {
                        if p.is_dir() && seen_inc.insert(p.clone()) {
                            include_dirs.push(p);
                        }
                    }
                } else if tok == "-D" && ti + 1 < toks.len() {
                    if let Some((k, v)) = parse_define_token(toks[ti + 1]) {
                        if seen_def.insert(k.clone()) {
                            defines.push((k, v));
                        }
                    }
                    ti += 2;
                    continue;
                } else if let Some(rest) = tok.strip_prefix("-D") {
                    if let Some((k, v)) = parse_define_token(rest) {
                        if seen_def.insert(k.clone()) {
                            defines.push((k, v));
                        }
                    }
                }
                ti += 1;
            }
        }
    }

    let (all_sources_vec, all_headers_vec) = if sources.is_empty() || include_dirs.is_empty() {
        let (s, h) = ensure_scanned(scanned, root);
        if sources.is_empty() {
            sources = s.to_vec();
        }
        if include_dirs.is_empty() {
            include_dirs = infer_include_dirs_from_sources(root, &sources, h);
        }
        (s.to_vec(), h.to_vec())
    } else {
        (sources.clone(), Vec::new())
    };

    let is_arm_gcc = raw.contains("arm-none-eabi");
    let domain = if is_arm_gcc {
        DomainProfile::EmbeddedMcu
    } else {
        infer_domain_from_paths_and_files(root, &sources, &all_headers_vec)
    };
    let arch_bits = if is_arm_gcc || domain == DomainProfile::EmbeddedMcu {
        32
    } else {
        64
    };

    Some(WorkspaceProjectModel {
        root_dir: root.to_path_buf(),
        domain_profile: domain,
        source_kind: ProjectSourceKind::MakefileStatic,
        targets: vec![BuildTarget {
            name: "Makefile (Static)".to_string(),
            project_file: Some(makefile_path.to_path_buf()),
            compiler_flavor: CompilerFlavor::Gcc,
            arch_bits,
            target_abi: None,
            sources,
            headers: Vec::new(),
            include_dirs,
            defines,
            excluded_files: Vec::new(),
            per_file_flags: HashMap::new(),
            msp_stack_bytes: None,
            msp_stack_source: None,
        }],
        active_target_index: 0,
        all_source_files: all_sources_vec,
        all_header_files: all_headers_vec,
    })
}

fn parse_cpp_properties(
    root: &Path,
    props_path: &Path,
    all_sources: &[PathBuf],
    all_headers: &[PathBuf],
) -> Option<WorkspaceProjectModel> {
    let text = read_text_auto(props_path)?;
    let val: Value = serde_json::from_str(&text).ok()?;
    let cfgs = val.get("configurations")?.as_array()?;
    let domain = infer_domain_from_paths_and_files(root, all_sources, all_headers);
    let mut targets = Vec::new();

    for cfg in cfgs {
        let name = cfg
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Default")
            .to_string();
        let mut include_dirs = Vec::new();
        let mut seen_inc = HashSet::new();
        if let Some(incs) = cfg.get("includePath").and_then(|v| v.as_array()) {
            for inc in incs {
                if let Some(raw) = inc.as_str() {
                    let clean = raw
                        .replace("${workspaceFolder}", ".")
                        .replace("/**", "");
                    if let Some(p) = resolve_existing_path(root, &clean) {
                        if p.is_dir() && seen_inc.insert(p.clone()) {
                            include_dirs.push(p);
                        }
                    }
                }
            }
        }
        let mut defines = Vec::new();
        let mut seen_def = HashSet::new();
        if let Some(defs) = cfg.get("defines").and_then(|v| v.as_array()) {
            for d in defs {
                if let Some(raw) = d.as_str() {
                    if let Some((k, v)) = parse_define_token(raw) {
                        if seen_def.insert(k.clone()) {
                            defines.push((k, v));
                        }
                    }
                }
            }
        }
        let compiler_path = cfg
            .get("compilerPath")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let intelli_mode = cfg
            .get("intelliSenseMode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let (mut flavor, mut cfg_arch_bits) = if !compiler_path.is_empty() {
            detect_compiler_flavor(compiler_path)
        } else {
            (CompilerFlavor::Unknown, 64)
        };
        if intelli_mode.contains("msvc") {
            flavor = CompilerFlavor::Msvc;
        } else if intelli_mode.contains("clang") && flavor == CompilerFlavor::Unknown {
            flavor = CompilerFlavor::Clang;
        } else if intelli_mode.contains("gcc") && flavor == CompilerFlavor::Unknown {
            flavor = CompilerFlavor::Gcc;
        }
        if intelli_mode.contains("arm") && !intelli_mode.contains("arm64") {
            cfg_arch_bits = 32;
        } else if intelli_mode.contains("x86") && !intelli_mode.contains("x64") {
            cfg_arch_bits = 32;
        } else if domain == DomainProfile::EmbeddedMcu && compiler_path.is_empty() && intelli_mode.is_empty() {
            cfg_arch_bits = 32;
        }
        targets.push(BuildTarget {
            name,
            project_file: Some(props_path.to_path_buf()),
            compiler_flavor: flavor,
            arch_bits: cfg_arch_bits,
            target_abi: None,
            sources: all_sources.to_vec(),
            headers: Vec::new(),
            include_dirs,
            defines,
            excluded_files: Vec::new(),
            per_file_flags: HashMap::new(),
            msp_stack_bytes: None,
            msp_stack_source: None,
        });
    }

    if targets.is_empty() {
        return None;
    }

    Some(WorkspaceProjectModel {
        root_dir: root.to_path_buf(),
        domain_profile: domain,
        source_kind: ProjectSourceKind::CppProperties,
        targets,
        active_target_index: 0,
        all_source_files: all_sources.to_vec(),
        all_header_files: all_headers.to_vec(),
    })
}

fn detect_linker_or_startup_stack(root: &Path) -> (Option<u32>, Option<String>) {
    static STACK_RE: OnceLock<Regex> = OnceLock::new();
    let stack_re = STACK_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:Stack_Size\s+EQU|_Min_Stack_Size\s*=|size_of_stack\s*=)\s*(0x[0-9a-fA-F]+|\d+)",
        )
        .unwrap()
    });
    for (visited, entry) in WalkDir::new(root)
        .max_depth(4)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || !is_ignored_dir_name(&e.file_name().to_string_lossy())
        })
        .flatten()
        .enumerate()
    {
        if visited > 4000 {
            break;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if matches!(ext, "s" | "S" | "ld" | "sct" | "icf") {
            if let Some(txt) = read_text_auto(entry.path()) {
                if let Some(caps) = stack_re.captures(&txt) {
                    let raw = &caps[1];
                    let parsed = if let Some(hex) =
                        raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X"))
                    {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        raw.parse::<u32>().ok()
                    };
                    if let Some(v) = parsed {
                        if (128..=131072).contains(&v) {
                            let fname = entry.file_name().to_string_lossy();
                            return (
                                Some(v),
                                Some(format!("{} (Stack_Size = {} / {}B)", fname, raw, v)),
                            );
                        }
                    }
                }
            }
        }
    }
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_linux_kbuild_and_dot_config_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("include")).unwrap();
        fs::write(
            root.join(".config"),
            "CONFIG_HTIX_DRV=m\n# CONFIG_UNUSED_DRV is not set\n",
        )
        .unwrap();
        fs::write(
            root.join("Kbuild"),
            "obj-$(CONFIG_HTIX_DRV) += htix.o\nhtix-objs := core.o i2c.o\nccflags-y += -I$(src)/include -DHTIX_DBG\n",
        )
        .unwrap();
        fs::write(root.join("core.c"), "int core_init(void) { return 0; }").unwrap();
        fs::write(root.join("i2c.c"), "int i2c_xfer(void) { return 0; }").unwrap();
        fs::write(root.join("unused.c"), "int dead_code(void) { return 0; }").unwrap();

        let model = discover_project_model(root);
        assert_eq!(model.domain_profile, DomainProfile::LinuxKernel);
        assert_eq!(model.source_kind, ProjectSourceKind::LinuxKbuild);
        let t = model.active_target().unwrap();
        let names: Vec<String> = t
            .sources
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(names.contains(&"core.c".to_string()));
        assert!(names.contains(&"i2c.c".to_string()));
        assert!(!names.contains(&"unused.c".to_string()));
        assert!(t.defines.iter().any(|(k, _)| k == "CONFIG_HTIX_DRV"));
        assert!(t.defines.iter().any(|(k, _)| k == "HTIX_DBG"));
    }

    #[test]
    fn test_pure_directory_include_reverse_solver() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src/core")).unwrap();
        fs::create_dir_all(root.join("custom_inc/sub")).unwrap();
        fs::write(root.join("custom_inc/sub/my_api.h"), "void api_run(void);").unwrap();
        fs::write(
            root.join("src/core/main.c"),
            "#include \"sub/my_api.h\"\nint main(void) { api_run(); return 0; }\n",
        )
        .unwrap();

        let model = discover_project_model(root);
        assert_eq!(model.source_kind, ProjectSourceKind::IncludeInferred);
        let t = model.active_target().unwrap();
        let custom_inc_canon = fs::canonicalize(root.join("custom_inc")).unwrap();
        assert!(t.include_dirs.contains(&custom_inc_canon));
    }

    #[test]
    fn test_empty_or_stale_compile_commands_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.c"), "int main(void) { return 0; }\n").unwrap();
        fs::write(
            root.join("compile_commands.json"),
            r#"[{"directory": "/nonexistent", "file": "does_not_exist.c", "command": "gcc -c does_not_exist.c"}]"#,
        )
        .unwrap();

        let model = discover_project_model(root);
        assert_eq!(model.source_kind, ProjectSourceKind::IncludeInferred);
        let t = model.active_target().unwrap();
        assert_eq!(t.sources.len(), 1);
    }

    #[test]
    fn test_qmake_pro_pri_and_subdirs_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("app/inc")).unwrap();
        fs::create_dir_all(root.join("core")).unwrap();

        fs::write(
            root.join("workspace.pro"),
            "TEMPLATE = subdirs\nSUBDIRS += \\\n    core \\\n    app\n",
        )
        .unwrap();
        fs::write(
            root.join("core/core.pro"),
            "QT += core\nDEFINES += CORE_ENABLED=1\nHEADERS += base.h\nSOURCES += base.cpp\n",
        )
        .unwrap();
        fs::write(root.join("core/base.h"), "class Base {};\n").unwrap();
        fs::write(root.join("core/base.cpp"), "#include \"base.h\"\n").unwrap();

        fs::write(
            root.join("app/common.pri"),
            "INCLUDEPATH += $$PWD/inc\nDEFINES += APP_PRI_FLAG\nSOURCES += helper.cpp\n",
        )
        .unwrap();
        fs::write(
            root.join("app/app.pro"),
            "QT += core widgets\ninclude($$PWD/common.pri)\nHEADERS += main_window.h\nSOURCES += main_window.cpp\n",
        )
        .unwrap();
        fs::write(root.join("app/inc/cfg.h"), "#define CFG 1\n").unwrap();
        fs::write(root.join("app/main_window.h"), "class MainWindow {};\n").unwrap();
        fs::write(root.join("app/main_window.cpp"), "#include \"main_window.h\"\n").unwrap();
        fs::write(root.join("app/helper.cpp"), "void helper() {}\n").unwrap();

        let model = discover_project_model(root);
        assert_eq!(model.source_kind, ProjectSourceKind::QmakePro);
        let t = model.active_target().unwrap();
        let src_names: Vec<String> = t
            .sources
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(src_names.contains(&"base.cpp".to_string()));
        assert!(src_names.contains(&"main_window.cpp".to_string()));
        assert!(src_names.contains(&"helper.cpp".to_string()));
        assert!(t.defines.iter().any(|(k, _)| k == "QT_WIDGETS_LIB"));
        assert!(t.defines.iter().any(|(k, _)| k == "APP_PRI_FLAG"));
        assert!(t.defines.iter().any(|(k, _)| k == "CORE_ENABLED"));
        let app_inc = fs::canonicalize(root.join("app/inc")).unwrap();
        assert!(t.include_dirs.contains(&app_inc));
    }

    #[test]
    fn test_partial_compile_commands_supplements_qt_subproject() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("firmware")).unwrap();
        fs::create_dir_all(root.join("qt_tool")).unwrap();

        let fw_c = root.join("firmware/fw.c");
        fs::write(&fw_c, "int fw_main(void) { return 0; }\n").unwrap();
        let cdb = serde_json::json!([{
            "directory": root.to_string_lossy(),
            "file": fw_c.to_string_lossy(),
            "arguments": ["gcc", "-DFW_ONLY", "-c", "firmware/fw.c"]
        }]);
        fs::write(root.join("compile_commands.json"), cdb.to_string()).unwrap();

        fs::write(
            root.join("qt_tool/qt_tool.pro"),
            "QT += widgets\nHEADERS += ui.h\nSOURCES += ui.cpp worker.cpp\n",
        )
        .unwrap();
        fs::write(root.join("qt_tool/ui.h"), "class Ui {};\n").unwrap();
        fs::write(root.join("qt_tool/ui.cpp"), "#include \"ui.h\"\nvoid ui_run() {}\n").unwrap();
        fs::write(root.join("qt_tool/worker.cpp"), "void worker_run() {}\n").unwrap();

        let model = discover_project_model(root);
        assert!(
            model.targets.len() >= 3,
            "Hybrid repo should preserve CDB target, add qmake target, and create merged target"
        );
        let active = model.active_target().unwrap();
        let names: Vec<String> = active
            .sources
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(names.contains(&"fw.c".to_string()));
        assert!(names.contains(&"ui.cpp".to_string()));
        assert!(names.contains(&"worker.cpp".to_string()));
    }

    #[test]
    fn test_cmake_target_define_skip_and_cdb_rsp_and_target_subdir_kept() {
        // 1. CMake target_compile_definitions must skip target name & keep src/target/stm32/drv.c
        let dir1 = tempfile::tempdir().unwrap();
        let root1 = dir1.path();
        fs::create_dir_all(root1.join("src/target/stm32")).unwrap();
        fs::write(root1.join("src/target/stm32/drv.c"), "void drv_init(void) {}\n").unwrap();
        fs::write(
            root1.join("CMakeLists.txt"),
            "add_executable(my_app src/target/stm32/drv.c)\ntarget_compile_definitions(my_app PRIVATE REAL_MACRO=1)\n",
        )
        .unwrap();
        let m1 = discover_project_model(root1);
        let t1 = m1.active_target().unwrap();
        assert!(t1.defines.iter().any(|(k, _)| k == "REAL_MACRO"));
        assert!(
            !t1.defines.iter().any(|(k, _)| k == "my_app"),
            "CMake target name must not be injected as -Dmy_app"
        );
        assert!(
            t1.sources.iter().any(|p| normalize_slash(p).ends_with("src/target/stm32/drv.c")),
            "Embedded src/target/ directory must not be skipped"
        );

        // 2. compile_commands.json expands @flags.rsp and stores per-file defines
        let dir2 = tempfile::tempdir().unwrap();
        let root2 = dir2.path();
        fs::create_dir_all(root2.join("inc")).unwrap();
        fs::write(root2.join("flags.rsp"), "-Iinc -DFROM_RSP=42").unwrap();
        let main_c = root2.join("main.c");
        fs::write(&main_c, "int main(void) { return 0; }\n").unwrap();
        let cdb = json!([{
            "directory": root2.to_string_lossy(),
            "file": main_c.to_string_lossy(),
            "command": "gcc @flags.rsp -c main.c"
        }]);
        fs::write(root2.join("compile_commands.json"), cdb.to_string()).unwrap();
        let m2 = discover_project_model(root2);
        let t2 = m2.active_target().unwrap();
        assert!(t2.defines.iter().any(|(k, v)| k == "FROM_RSP" && v.as_deref() == Some("42")));
        assert!(!t2.per_file_flags.is_empty());
    }

    #[test]
    fn test_msvc_clang_cl_flags_nested_rsp_and_case_insensitive_walk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("ext_sdk/inc")).unwrap();
        fs::create_dir_all(root.join("build/sub")).unwrap();
        fs::create_dir_all(root.join("Core/Src")).unwrap();

        let main_cpp = root.join("Core/Src/AppMain.cpp");
        fs::write(&main_cpp, "int main() { return 0; }\n").unwrap();
        fs::write(root.join("ext_sdk/inc/sdk.hpp"), "void sdk_init();\n").unwrap();

        // Nested response file resolved relative to parent response file directory (`build/sub/inner.rsp`)
        fs::write(
            root.join("build/sub/inner.rsp"),
            "/external:Iext_sdk/inc /DWIN_INNER=7 /std:c++20 /arch:IA32",
        )
        .unwrap();
        fs::write(root.join("build/sub/outer.rsp"), "@inner.rsp").unwrap();

        let cdb = json!([{
            "directory": root.to_string_lossy(),
            "file": main_cpp.to_string_lossy(),
            "command": "C:/MSVC/Hostx64/x86/cl.exe @build/sub/outer.rsp /DWIN_OUTER=1 /c Core/Src/AppMain.cpp"
        }]);
        fs::write(root.join("compile_commands.json"), cdb.to_string()).unwrap();

        let model = discover_project_model(root);
        let t = model.active_target().unwrap();
        assert_eq!(t.compiler_flavor, CompilerFlavor::Msvc);
        assert_eq!(t.arch_bits, 32, "32-bit MSVC x86/cl.exe + /arch:IA32 must detect 32-bit");
        assert!(t.defines.iter().any(|(k, v)| k == "WIN_INNER" && v.as_deref() == Some("7")));
        assert!(t.defines.iter().any(|(k, v)| k == "WIN_OUTER" && v.as_deref() == Some("1")));
        let ext_inc = fs::canonicalize(root.join("ext_sdk/inc")).unwrap();
        assert!(t.include_dirs.contains(&ext_inc), "/external:I must register include dir");

        // Synthesized CDB for MSVC (`clang-cl`) must not inject GCC-only `-std=c++17` when `/std:c++20` is present
        let out_cdb_dir = dir.path().join("synth_cdb");
        let (cdb_out, cnt, driver) =
            synthesize_compile_commands_detailed(&model, None, &out_cdb_dir).unwrap();
        assert_eq!(cnt, 1);
        assert_eq!(driver, "clang-cl");
        let synth_txt = fs::read_to_string(cdb_out).unwrap();
        assert!(synth_txt.contains("/std:c++20"));
        assert!(!synth_txt.contains("-std=c++17"));

        // CMake `/D` define prefix stripping
        let dir_cm = tempfile::tempdir().unwrap();
        fs::write(dir_cm.path().join("a.cpp"), "void f() {}\n").unwrap();
        fs::write(
            dir_cm.path().join("CMakeLists.txt"),
            "add_definitions(/DUNICODE /D_WIN32_WINNT=0x0A00)\nadd_executable(app a.cpp)\n",
        )
        .unwrap();
        let cm_model = discover_project_model(dir_cm.path());
        let cm_t = cm_model.active_target().unwrap();
        assert!(cm_t.defines.iter().any(|(k, _)| k == "UNICODE"));
        assert!(!cm_t.defines.iter().any(|(k, _)| k == "/DUNICODE"));

        // Case-insensitive directory walker for Windows-authored Keil/IAR paths on case-sensitive OSes
        let mismatched = root.join("core").join("src").join("appmain.cpp");
        let walked = resolve_case_insensitive_walk(&mismatched).expect("case-insensitive walk");
        assert_eq!(walked, fs::canonicalize(&main_cpp).unwrap());
    }
}
