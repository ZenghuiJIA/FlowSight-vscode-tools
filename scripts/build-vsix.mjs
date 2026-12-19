#!/usr/bin/env node
/**
 * Cross-platform FlowSight VSIX builder & verifier (Windows / macOS / Linux).
 *
 * Usage:
 *   node scripts/build-vsix.mjs                        # Build & verify host-native VSIX
 *   node scripts/build-vsix.mjs --target darwin-arm64  # Build & verify specific VS Code target
 *   node scripts/build-vsix.mjs --universal            # Package universal VSIX from pre-staged extension/bin/*
 *   node scripts/build-vsix.mjs --verify-only <file.vsix> <universal|win32-x64|...>
 */

import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath } from "node:url";
import * as zlib from "node:zlib";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const ROOT_DIR = path.resolve(__dirname, "..");
const EXT_DIR = path.join(ROOT_DIR, "extension");

export const TARGET_CONFIG = {
  "win32-x64": {
    rustTriple: "x86_64-pc-windows-msvc",
    binName: "flowsightd.exe",
    zipEntry: "extension/bin/win32-x64/flowsightd.exe",
  },
  "win32-arm64": {
    rustTriple: "aarch64-pc-windows-msvc",
    binName: "flowsightd.exe",
    zipEntry: "extension/bin/win32-arm64/flowsightd.exe",
  },
  "linux-x64": {
    rustTriple: "x86_64-unknown-linux-gnu",
    binName: "flowsightd",
    zipEntry: "extension/bin/linux-x64/flowsightd",
  },
  "linux-arm64": {
    rustTriple: "aarch64-unknown-linux-gnu",
    binName: "flowsightd",
    zipEntry: "extension/bin/linux-arm64/flowsightd",
  },
  "darwin-arm64": {
    rustTriple: "aarch64-apple-darwin",
    binName: "flowsightd",
    zipEntry: "extension/bin/darwin-arm64/flowsightd",
  },
  "darwin-x64": {
    rustTriple: "x86_64-apple-darwin",
    binName: "flowsightd",
    zipEntry: "extension/bin/darwin-x64/flowsightd",
  },
};

export const UNIVERSAL_PLATFORMS = [
  "linux-x64",
  "linux-arm64",
  "win32-x64",
  "darwin-arm64",
  "darwin-x64",
];

const BASE_REQUIRED = [
  "extension/package.json",
  "extension/out/extension.js",
  "extension/media/assets/index.js",
  "extension/media/assets/index.css",
  "extension/resources/flowsight-icon.svg",
  "extension/icon.png",
];

function detectHostTarget() {
  const plat =
    process.platform === "win32"
      ? "win32"
      : process.platform === "darwin"
        ? "darwin"
        : "linux";
  const arch = process.arch === "arm64" ? "arm64" : "x64";
  return `${plat}-${arch}`;
}

function runCmd(cmd, args, opts = {}) {
  const isWinNpm =
    process.platform === "win32" && (cmd === "npm" || cmd === "npx");
  const res = spawnSync(cmd, args, {
    cwd: opts.cwd ?? ROOT_DIR,
    stdio: "inherit",
    shell: isWinNpm,
    env: { ...process.env, ...(opts.env ?? {}) },
  });
  if (res.error) {
    throw res.error;
  }
  if (res.status !== 0) {
    throw new Error(`Command failed (exit ${res.status}): ${cmd} ${args.join(" ")}`);
  }
}

/**
 * Pure Node.js ZIP Central Directory parser so VSIX verification has zero dependency
 * on Python (never hitting Windows Store `python.exe` exit code 9009).
 */
export function parseZipArchive(zipPath) {
  const buf = fs.readFileSync(zipPath);
  const minEocdSize = 22;
  if (buf.length < minEocdSize) {
    throw new Error(`Invalid ZIP archive (too small: ${buf.length} bytes)`);
  }

  let eocdOffset = -1;
  const maxCommentScan = Math.max(0, buf.length - minEocdSize - 65535);
  for (let i = buf.length - minEocdSize; i >= maxCommentScan; i--) {
    if (buf.readUInt32LE(i) === 0x06054b50) {
      eocdOffset = i;
      break;
    }
  }
  if (eocdOffset < 0) {
    throw new Error("ZIP End-of-Central-Directory signature not found");
  }

  const totalEntries = buf.readUInt16LE(eocdOffset + 10);
  const cdSize = buf.readUInt32LE(eocdOffset + 12);
  const cdOffset = buf.readUInt32LE(eocdOffset + 16);
  if (cdOffset + cdSize > buf.length) {
    throw new Error("Corrupt ZIP central directory bounds");
  }

  const entries = new Map();
  let ptr = cdOffset;
  for (let idx = 0; idx < totalEntries && ptr < cdOffset + cdSize; idx++) {
    const sig = buf.readUInt32LE(ptr);
    if (sig !== 0x02014b50) {
      throw new Error(`Unexpected ZIP central directory header signature at ${ptr}`);
    }
    const compressionMethod = buf.readUInt16LE(ptr + 10);
    const compressedSize = buf.readUInt32LE(ptr + 20);
    const uncompressedSize = buf.readUInt32LE(ptr + 24);
    const nameLen = buf.readUInt16LE(ptr + 28);
    const extraLen = buf.readUInt16LE(ptr + 30);
    const commentLen = buf.readUInt16LE(ptr + 32);
    const externalAttr = buf.readUInt32LE(ptr + 38);
    const localHeaderOffset = buf.readUInt32LE(ptr + 42);
    const rawName = buf
      .subarray(ptr + 46, ptr + 46 + nameLen)
      .toString("utf8")
      .replace(/\\/g, "/");

    entries.set(rawName, {
      filename: rawName,
      compressionMethod,
      compressedSize,
      uncompressedSize,
      externalAttr,
      localHeaderOffset,
    });
    ptr += 46 + nameLen + extraLen + commentLen;
  }

  const readEntryText = (entryName) => {
    const meta = entries.get(entryName);
    if (!meta) return null;
    const lh = meta.localHeaderOffset;
    if (buf.readUInt32LE(lh) !== 0x04034b50) {
      throw new Error(`Invalid ZIP local file header for ${entryName}`);
    }
    const lNameLen = buf.readUInt16LE(lh + 26);
    const lExtraLen = buf.readUInt16LE(lh + 28);
    const dataStart = lh + 30 + lNameLen + lExtraLen;
    const compSlice = buf.subarray(dataStart, dataStart + meta.compressedSize);
    if (meta.compressionMethod === 0) {
      return compSlice.toString("utf8");
    }
    if (meta.compressionMethod === 8) {
      return zlib.inflateRawSync(compSlice).toString("utf8");
    }
    throw new Error(`Unsupported ZIP compression method ${meta.compressionMethod} on ${entryName}`);
  };

  return { entries, readEntryText };
}

export function verifyVsixArchive(vsixPath, mode) {
  let required;
  let allowedPlatforms;
  if (mode === "universal") {
    required = [
      ...BASE_REQUIRED,
      ...UNIVERSAL_PLATFORMS.map((p) => TARGET_CONFIG[p].zipEntry),
    ];
    allowedPlatforms = new Set(UNIVERSAL_PLATFORMS);
  } else if (Object.prototype.hasOwnProperty.call(TARGET_CONFIG, mode)) {
    required = [...BASE_REQUIRED, TARGET_CONFIG[mode].zipEntry];
    allowedPlatforms = new Set([mode]);
  } else {
    throw new Error(
      `Unknown verify mode "${mode}", expected "universal" or one of ${Object.keys(TARGET_CONFIG).join(", ")}`
    );
  }

  const { entries, readEntryText } = parseZipArchive(vsixPath);
  const names = new Set(entries.keys());

  const missing = required.filter((item) => !names.has(item));
  const foreign = [...names]
    .filter((name) => {
      if (!name.startsWith("extension/bin/")) return false;
      const parts = name.split("/");
      return parts.length >= 3 && parts[2] && !allowedPlatforms.has(parts[2]);
    })
    .sort();

  console.log(`VSIX: ${vsixPath}`);
  console.log(`mode: ${mode}`);
  console.log(`entries: ${names.size}`);
  for (const item of required) {
    console.log(`  ${names.has(item) ? "ok  " : "MISS"}  ${item}`);
  }

  const problems = [];
  if (missing.length > 0) {
    problems.push(`missing required entries: ${JSON.stringify(missing)}`);
  }
  if (foreign.length > 0) {
    problems.push(`unexpected platform binaries: ${JSON.stringify(foreign)}`);
  }

  for (const cfg of Object.values(TARGET_CONFIG)) {
    const info = entries.get(cfg.zipEntry);
    if (!info) continue;
    if (info.uncompressedSize <= 0) {
      problems.push(`daemon binary is empty (0 bytes): ${cfg.zipEntry}`);
    }
    if (!cfg.zipEntry.endsWith(".exe")) {
      const unixMode = (info.externalAttr >>> 16) & 0o777;
      if (unixMode === 0 || (unixMode & 0o111) === 0) {
        problems.push(
          `Unix daemon binary missing +x permission (0o${unixMode.toString(8)}): ${cfg.zipEntry}`
        );
      }
    }
  }

  const manifestXml = readEntryText("extension.vsixmanifest");
  let targetPlatform = null;
  if (manifestXml !== null) {
    const match = /TargetPlatform="([^"]*)"/.exec(manifestXml);
    targetPlatform = match ? match[1] : "";
  }

  if (targetPlatform === null) {
    problems.push("extension.vsixmanifest not found in the package");
  } else if (mode === "universal") {
    if (targetPlatform) {
      problems.push(`universal package must not declare TargetPlatform, got "${targetPlatform}"`);
    }
  } else if (targetPlatform !== mode) {
    problems.push(`TargetPlatform is "${targetPlatform}", expected "${mode}"`);
  }

  console.log(`TargetPlatform: ${JSON.stringify(targetPlatform)}`);

  if (problems.length > 0) {
    for (const p of problems) {
      console.error(`ERROR: ${p}`);
    }
    throw new Error(`VSIX verification failed with ${problems.length} issue(s).`);
  }
  console.log("verify OK");
}

function parseCliArgs(argv) {
  let mode = "target";
  let target = process.env.VSIX_TARGET || "";
  let skipWebview = false;
  let skipDaemon = false;
  let verifyOnly = null;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--universal") {
      mode = "universal";
    } else if (arg === "--target") {
      target = argv[++i] || "";
    } else if (arg.startsWith("--target=")) {
      target = arg.slice("--target=".length);
    } else if (arg === "--skip-webview") {
      skipWebview = true;
    } else if (arg === "--skip-daemon") {
      skipDaemon = true;
    } else if (arg === "--verify-only") {
      verifyOnly = { vsix: argv[++i], mode: argv[++i] };
    } else if (arg === "-h" || arg === "--help") {
      console.log(
        "Usage: node scripts/build-vsix.mjs [--target <plat-arch> | --universal] [--skip-webview] [--skip-daemon] [--verify-only <vsix> <mode>]"
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  if (!target) {
    target = detectHostTarget();
  }
  return { mode, target, skipWebview, skipDaemon, verifyOnly };
}

function runVscePackage(vsceArgs) {
  const localVsceJs = path.join(EXT_DIR, "node_modules", "@vscode", "vsce", "vsce");
  if (fs.existsSync(localVsceJs)) {
    runCmd(process.execPath, [localVsceJs, "package", ...vsceArgs], { cwd: EXT_DIR });
  } else {
    runCmd("npx", ["vsce", "package", ...vsceArgs], { cwd: EXT_DIR });
  }
}

function main() {
  const opts = parseCliArgs(process.argv.slice(2));
  if (opts.verifyOnly) {
    if (!opts.verifyOnly.vsix || !opts.verifyOnly.mode) {
      throw new Error("Usage: node scripts/build-vsix.mjs --verify-only <vsix> <mode>");
    }
    verifyVsixArchive(path.resolve(opts.verifyOnly.vsix), opts.verifyOnly.mode);
    return;
  }

  const extPkg = JSON.parse(fs.readFileSync(path.join(EXT_DIR, "package.json"), "utf8"));
  const version = extPkg.version;
  const hostTarget = detectHostTarget();

  if (opts.mode === "universal") {
    console.log("[1/4] Validating pre-staged universal daemon binaries in extension/bin/...");
    for (const plat of UNIVERSAL_PLATFORMS) {
      const cfg = TARGET_CONFIG[plat];
      const stagedPath = path.join(EXT_DIR, "bin", plat, cfg.binName);
      if (!fs.existsSync(stagedPath) || !fs.statSync(stagedPath).isFile()) {
        throw new Error(
          `Missing staged binary for ${plat} at ${stagedPath}. Stage all universal binaries before running --universal.`
        );
      }
      if (!cfg.binName.endsWith(".exe") && process.platform !== "win32") {
        fs.chmodSync(stagedPath, 0o755);
      }
    }
  } else {
    const cfg = TARGET_CONFIG[opts.target];
    if (!cfg) {
      throw new Error(
        `Unsupported target "${opts.target}". Supported: ${Object.keys(TARGET_CONFIG).join(", ")}`
      );
    }

    const isCrossCompile = opts.target !== hostTarget;
    if (!opts.skipDaemon) {
      console.log(
        `[1/5] Building Rust daemon (flowsightd) for ${opts.target}${isCrossCompile ? ` (--target ${cfg.rustTriple})` : ""}...`
      );
      const cargoArgs = ["build", "--release", "-p", "flowsightd"];
      if (isCrossCompile) {
        cargoArgs.push("--target", cfg.rustTriple);
      }
      runCmd("cargo", cargoArgs);
    }

    const builtBinPath = isCrossCompile
      ? path.join(ROOT_DIR, "target", cfg.rustTriple, "release", cfg.binName)
      : path.join(ROOT_DIR, "target", "release", cfg.binName);
    if (!fs.existsSync(builtBinPath)) {
      throw new Error(`Compiled daemon binary not found at ${builtBinPath}`);
    }

    console.log(`[2/5] Staging daemon into extension/bin/${opts.target}/${cfg.binName}...`);
    const extBinRoot = path.join(EXT_DIR, "bin");
    fs.rmSync(extBinRoot, { recursive: true, force: true });
    const stageDir = path.join(extBinRoot, opts.target);
    fs.mkdirSync(stageDir, { recursive: true });
    const stagedBin = path.join(stageDir, cfg.binName);
    fs.copyFileSync(builtBinPath, stagedBin);
    if (!cfg.binName.endsWith(".exe") && process.platform !== "win32") {
      fs.chmodSync(stagedBin, 0o755);
    }
  }

  if (!opts.skipWebview) {
    console.log("[3/5] Building Webview UI -> extension/media...");
    runCmd("npm", ["--prefix", "webview-ui", "run", "build"]);
  }

  console.log("[4/5] Compiling VS Code Extension -> extension/out...");
  runCmd("npm", ["--prefix", "extension", "run", "compile"]);

  const outFileName =
    opts.mode === "universal"
      ? `flowsight-${version}.vsix`
      : `flowsight-${version}-${opts.target}.vsix`;
  const outAbsPath = path.join(ROOT_DIR, outFileName);
  const outRelFromExt = `../${outFileName}`;

  console.log(
    `[5/5] Packaging VSIX (${opts.mode === "universal" ? "universal" : `target: ${opts.target}`})...`
  );
  const vsceArgs =
    opts.mode === "universal"
      ? ["--no-dependencies", "--out", outRelFromExt]
      : ["--target", opts.target, "--no-dependencies", "--out", outRelFromExt];
  runVscePackage(vsceArgs);

  verifyVsixArchive(outAbsPath, opts.mode === "universal" ? "universal" : opts.target);
  console.log(`Done: ${outAbsPath}`);
}

const isDirectRun =
  process.argv[1] && path.resolve(process.argv[1]) === path.resolve(__filename);
if (isDirectRun) {
  try {
    main();
  } catch (err) {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  }
}
