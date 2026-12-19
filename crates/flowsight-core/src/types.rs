use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DomainProfile {
    EmbeddedMcu,
    LinuxKernel,
    GeneralCcpp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProjectSourceKind {
    CompileCommands,
    LinuxKbuild,
    CmakeStatic,
    QmakePro,
    KeilUvprojx,
    IarEwp,
    EideYml,
    MakefileStatic,
    CppProperties,
    IncludeInferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CompilerFlavor {
    Armcc,
    Armclang,
    IarArm,
    IarRl78,
    Gcc,
    Clang,
    Msvc,
    KernelGcc,
    Unknown,
}

impl CompilerFlavor {
    pub fn as_str(&self) -> &'static str {
        match self {
            CompilerFlavor::Armcc => "ARMCC (Keil AC5)",
            CompilerFlavor::Armclang => "ARMCLANG (Keil AC6)",
            CompilerFlavor::IarArm => "IAR EWARM",
            CompilerFlavor::IarRl78 => "IAR RL78",
            CompilerFlavor::Gcc => "GCC / ARM-GCC",
            CompilerFlavor::Clang => "Clang",
            CompilerFlavor::Msvc => "MSVC / clang-cl",
            CompilerFlavor::KernelGcc => "Linux Kbuild GCC",
            CompilerFlavor::Unknown => "Static AST",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ArchLayer {
    App,
    Core,
    Callback,
    Hal,
}

impl ArchLayer {
    pub fn as_str(&self) -> &'static str {
        match self {
            ArchLayer::App => "APP",
            ArchLayer::Core => "CORE",
            ArchLayer::Callback => "CALLBACK",
            ArchLayer::Hal => "HAL",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EdgeKind {
    Direct,
    OpsTable,
    AsyncCallback,
    WeakOverride,
    VirtualDispatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EdgeRelationType {
    Call,
    Bind,
    InvokeCb,
    WeakHook,
    VirtualCall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EntryCategory {
    Isr,
    RtosTask,
    MainLoop,
    PublicApi,
    CmdTable,
    Initcall,
    DriverOps,
    FileOps,
    IrqWorkTimer,
    ExportApi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TargetAbi {
    Lp64,
    Llp64,
    Aapcs32,
    Ilp32,
    Avr16,
}

impl Default for TargetAbi {
    fn default() -> Self {
        TargetAbi::Lp64
    }
}

impl TargetAbi {
    pub fn infer(arch_bits: u8, flavor: CompilerFlavor, _domain: DomainProfile) -> Self {
        if arch_bits <= 16 {
            return TargetAbi::Avr16;
        }
        if arch_bits <= 32 {
            return match flavor {
                CompilerFlavor::Msvc => TargetAbi::Ilp32,
                _ => TargetAbi::Aapcs32,
            };
        }
        match flavor {
            CompilerFlavor::Msvc => TargetAbi::Llp64,
            _ => TargetAbi::Lp64,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            TargetAbi::Lp64 => "LP64",
            TargetAbi::Llp64 => "LLP64",
            TargetAbi::Aapcs32 => "AAPCS32",
            TargetAbi::Ilp32 => "ILP32",
            TargetAbi::Avr16 => "AVR16",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildTarget {
    pub name: String,
    pub project_file: Option<PathBuf>,
    pub compiler_flavor: CompilerFlavor,
    pub arch_bits: u8,
    #[serde(default)]
    pub target_abi: Option<TargetAbi>,
    pub sources: Vec<PathBuf>,
    pub headers: Vec<PathBuf>,
    pub include_dirs: Vec<PathBuf>,
    pub defines: Vec<(String, Option<String>)>,
    pub excluded_files: Vec<PathBuf>,
    #[serde(default)]
    pub per_file_flags: HashMap<PathBuf, Vec<String>>,
    pub msp_stack_bytes: Option<u32>,
    pub msp_stack_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceProjectModel {
    pub root_dir: PathBuf,
    pub domain_profile: DomainProfile,
    pub source_kind: ProjectSourceKind,
    pub targets: Vec<BuildTarget>,
    pub active_target_index: usize,
    pub all_source_files: Vec<PathBuf>,
    pub all_header_files: Vec<PathBuf>,
}

impl WorkspaceProjectModel {
    pub fn active_target(&self) -> Option<&BuildTarget> {
        self.targets
            .get(self.active_target_index)
            .or_else(|| self.targets.first())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SlotKey {
    GlobalVar(String),
    VarField(String, String),
    StructField(String, String),
    FieldOnly(String),
}

impl SlotKey {
    pub fn display_label(&self) -> String {
        match self {
            SlotKey::GlobalVar(v) => v.clone(),
            SlotKey::VarField(v, f) => format!("{}.{}", v, f),
            SlotKey::StructField(t, f) => format!("{}.{}", t, f),
            SlotKey::FieldOnly(f) => format!(".{}", f),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstParam {
    pub index: usize,
    pub name: String,
    pub type_name: Option<String>,
    pub is_ptr: bool,
    pub is_fn_ptr: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstLocalDecl {
    pub name: String,
    pub type_str: String,
    pub base_type: String,
    pub is_ptr: bool,
    pub is_static: bool,
    pub array_dims: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstLambdaCall {
    pub callee: String,
    pub qualifier: Option<String>,
    pub receiver_var: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstCallArg {
    pub index: usize,
    pub raw_text: String,
    pub ident: Option<String>,
    pub address_of_ident: Option<String>,
    #[serde(default)]
    pub is_lambda: bool,
    #[serde(default)]
    pub lambda_calls: Vec<AstLambdaCall>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstDirectCall {
    pub callee: String,
    pub qualifier: Option<String>,
    #[serde(default)]
    pub receiver_var: Option<String>,
    #[serde(default)]
    pub receiver_call: Option<String>,
    pub line: usize,
    pub col: usize,
    pub expr: String,
    pub args: Vec<AstCallArg>,
    #[serde(default)]
    pub arg_types: Vec<Option<String>>,
    #[serde(default)]
    pub is_explicit_qualified: bool,
    #[serde(default)]
    pub is_value_receiver: bool,
    #[serde(default)]
    pub is_emit: bool,
    pub conditions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstIndirectCall {
    pub receiver: String,
    pub receiver_type: Option<String>,
    pub field: Option<String>,
    pub callee_param_index: Option<usize>,
    pub slot_keys: Vec<SlotKey>,
    pub line: usize,
    pub col: usize,
    pub expr: String,
    pub conditions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstSlotWrite {
    pub lhs_slots: Vec<SlotKey>,
    pub lhs_field: Option<String>,
    pub rhs_ident: String,
    pub rhs_param_index: Option<usize>,
    pub line: usize,
    pub expr: String,
    pub conditions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstSlotCopy {
    pub dst_slots: Vec<SlotKey>,
    pub src_slots: Vec<SlotKey>,
    pub line: usize,
    pub expr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstParamForward {
    pub param_index: usize,
    pub callee: String,
    pub callee_arg_index: usize,
    pub line: usize,
    pub expr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeFieldSummary {
    pub name: String,
    pub base_type: String,
    pub is_ptr: bool,
    pub is_fn_ptr: bool,
    pub array_dims: Vec<String>,
    #[serde(default)]
    pub bitfield_bits: Option<u8>,
    #[serde(default)]
    pub bitfield_bits_expr: Option<String>,
    #[serde(default)]
    pub explicit_align: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeKind {
    Struct,
    Union,
    Class,
    Enum,
    TypedefAlias(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodDeclSummary {
    pub name: String,
    pub qualified_name: String,
    pub class_name: String,
    #[serde(default)]
    pub rel_file: String,
    pub param_type_sig: Vec<String>,
    pub min_arity: usize,
    pub max_arity: usize,
    pub is_const: bool,
    pub is_virtual: bool,
    pub is_pure_virtual: bool,
    pub is_override: bool,
    pub is_final: bool,
    pub is_static: bool,
    #[serde(default)]
    pub is_signal: bool,
    #[serde(default)]
    pub is_slot: bool,
    pub line_start: usize,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeDefSummary {
    pub name: String,
    pub kind: TypeKind,
    pub fields: Vec<TypeFieldSummary>,
    #[serde(default)]
    pub methods: Vec<MethodDeclSummary>,
    pub base_classes: Vec<String>,
    pub is_ptr_alias: bool,
    #[serde(default)]
    pub rel_file: String,
    #[serde(default)]
    pub line_start: usize,
    #[serde(default)]
    pub is_packed: bool,
    #[serde(default)]
    pub pack_align: Option<u32>,
    #[serde(default)]
    pub explicit_align: Option<u32>,
    #[serde(default)]
    pub enum_underlying: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructInitFieldBinding {
    pub field: String,
    pub target_fn: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalVarSummary {
    pub name: String,
    pub type_str: String,
    pub base_type: String,
    pub is_static: bool,
    #[serde(default)]
    pub is_extern: bool,
    pub is_ptr: bool,
    pub array_dims: Vec<String>,
    pub rel_file: String,
    pub line: usize,
    pub struct_init_bindings: Vec<StructInitFieldBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FuncSummary {
    pub name: String,
    pub qualified_name: String,
    pub class_name: Option<String>,
    pub namespace: Option<String>,
    #[serde(default)]
    pub return_type: Option<String>,
    pub signature: String,
    pub rel_file: String,
    pub line_start: usize,
    pub line_end: usize,
    pub name_line: usize,
    pub name_col: usize,
    pub is_static: bool,
    pub is_weak: bool,
    pub is_inline: bool,
    pub is_virtual: bool,
    pub is_override: bool,
    #[serde(default)]
    pub is_final: bool,
    #[serde(default)]
    pub is_const_method: bool,
    #[serde(default)]
    pub is_signal: bool,
    #[serde(default)]
    pub is_slot: bool,
    pub is_isr: bool,
    pub initcall_kind: Option<String>,
    pub doc_brief: Option<String>,
    pub snippet: String,
    pub has_switch: bool,
    pub switch_expr: Option<String>,
    pub switch_cases: Vec<String>,
    pub params: Vec<AstParam>,
    #[serde(default)]
    pub param_type_sig: Vec<String>,
    #[serde(default)]
    pub min_arity: usize,
    pub local_decls: Vec<AstLocalDecl>,
    pub has_vla_or_alloca: bool,
    pub direct_calls: Vec<AstDirectCall>,
    pub indirect_calls: Vec<AstIndirectCall>,
    pub slot_writes: Vec<AstSlotWrite>,
    pub slot_copies: Vec<AstSlotCopy>,
    pub param_forwards: Vec<AstParamForward>,
    pub config_assignments: Vec<String>,
    pub reads_globals: Vec<String>,
    pub writes_globals: Vec<String>,
    #[serde(default)]
    pub global_read_lines: HashMap<String, Vec<usize>>,
    #[serde(default)]
    pub global_write_lines: HashMap<String, Vec<usize>>,
    pub heap_apis: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclRef {
    pub name: String,
    #[serde(default)]
    pub qualified_name: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub param_type_sig: Vec<String>,
    pub is_extern: bool,
    pub line: usize,
    #[serde(default)]
    pub name_line: usize,
    #[serde(default)]
    pub name_col: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroCallInfo {
    pub macro_name: String,
    pub args: Vec<String>,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSymbolSummary {
    pub rel_file: String,
    pub abs_path: PathBuf,
    pub mtime_ns: u128,
    pub file_size: u64,
    pub content_hash: [u8; 32],
    pub is_cpp: bool,
    pub is_header: bool,
    pub includes: Vec<String>,
    #[serde(default)]
    pub using_namespaces: Vec<String>,
    pub const_macros: HashMap<String, i64>,
    pub all_defines: HashMap<String, Option<String>>,
    #[serde(default)]
    pub macro_call_bodies: HashMap<String, Vec<String>>,
    pub type_defs: Vec<TypeDefSummary>,
    pub globals: Vec<GlobalVarSummary>,
    pub functions: Vec<FuncSummary>,
    pub declarations: Vec<DeclRef>,
    pub top_level_macros: Vec<MacroCallInfo>,
    pub pruned_ifdef_lines: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalVarDto {
    pub name: String,
    pub type_str: String,
    pub bytes: u32,
    pub is_array: bool,
    pub is_vla: bool,
    pub is_large: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolNodeDto {
    pub id: String,
    pub name: String,
    pub qualified_name: String,
    pub signature: String,
    pub file: String,
    pub abs_path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub name_line: usize,
    pub name_col: usize,
    pub layer: ArchLayer,
    pub is_external: bool,
    pub is_static: bool,
    pub is_weak: bool,
    pub is_callback: bool,
    pub is_isr: bool,
    pub has_state_machine: bool,
    pub stack_bytes: u32,
    pub frame_overhead_bytes: u32,
    #[serde(default)]
    pub stack_is_su: bool,
    #[serde(default)]
    pub stack_is_dynamic: bool,
    #[serde(default)]
    pub param_type_sig: Vec<String>,
    pub local_vars: Vec<LocalVarDto>,
    pub stack_warnings: Vec<String>,
    pub reads_globals: Vec<String>,
    pub writes_globals: Vec<String>,
    pub calls_heap: bool,
    pub heap_apis: Vec<String>,
    pub snippet: String,
    pub brief: String,
    pub candidates: Vec<String>,
    pub unexpanded_incoming_count: usize,
    pub unexpanded_outgoing_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationEdgeDto {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: EdgeKind,
    pub relation_type: EdgeRelationType,
    pub label: Option<String>,
    pub registered_at: Option<String>,
    pub call_site_line: Option<usize>,
    pub call_site_file: Option<String>,
    pub call_site_expr: Option<String>,
    pub conditions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ButterflySliceResponse {
    pub center: SymbolNodeDto,
    pub upstream_nodes: Vec<SymbolNodeDto>,
    pub downstream_nodes: Vec<SymbolNodeDto>,
    pub edges: Vec<RelationEdgeDto>,
    pub total_incoming: usize,
    pub total_outgoing: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolRefDto {
    pub id: String,
    pub name: String,
    pub qualified_name: String,
    pub file: String,
    pub abs_path: String,
    pub line_start: usize,
    pub is_isr: bool,
    pub is_callback: bool,
    pub layer: ArchLayer,
    #[serde(default)]
    pub access_lines: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalVarInspectionDto {
    pub name: String,
    pub type_str: String,
    pub bytes: u32,
    pub file: String,
    pub abs_path: String,
    pub line: usize,
    pub is_static: bool,
    pub writers: Vec<SymbolRefDto>,
    pub readers: Vec<SymbolRefDto>,
    pub has_cross_context_race: bool,
    pub race_summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeFieldLayoutDto {
    pub name: String,
    pub type_str: String,
    #[serde(default)]
    pub base_type: String,
    pub offset_bytes: u32,
    pub size_bytes: u32,
    pub align_bytes: u32,
    pub padding_before_bytes: u32,
    pub is_ptr: bool,
    pub is_fn_ptr: bool,
    pub array_dims: Vec<String>,
    #[serde(default)]
    pub bitfield_bits: Option<u8>,
    #[serde(default)]
    pub bit_offset: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeLayoutDto {
    pub name: String,
    pub kind: String,
    pub total_bytes: u32,
    pub align_bytes: u32,
    pub tail_padding_bytes: u32,
    pub arch_bits: u8,
    #[serde(default)]
    pub abi_label: String,
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub abs_path: String,
    #[serde(default)]
    pub line: usize,
    #[serde(default)]
    pub is_packed: bool,
    #[serde(default)]
    pub optimized_total_bytes: Option<u32>,
    pub base_classes: Vec<String>,
    pub derived_classes: Vec<String>,
    pub fields: Vec<TypeFieldLayoutDto>,
    pub methods: Vec<MethodDeclSummary>,
    pub used_by: Vec<SymbolRefDto>,
    #[serde(default)]
    pub used_by_total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoverInfoDto {
    pub kind: String,
    pub title: String,
    pub markdown: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorResolveResponse {
    pub focus_symbol: Option<SymbolNodeDto>,
    pub enclosing_symbol: Option<SymbolNodeDto>,
    pub matched_by: String,
    #[serde(default)]
    pub entity_kind: String,
    #[serde(default)]
    pub global_var_info: Option<GlobalVarInspectionDto>,
    #[serde(default)]
    pub type_layout_info: Option<TypeLayoutDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureEntryDto {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub category: EntryCategory,
    pub entry_node_id: String,
    pub summary: String,
    pub file: String,
    pub line_start: usize,
    pub rtos_allocated_stack_bytes: Option<u32>,
    pub node_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowStepDto {
    pub id: String,
    pub stage: String,
    pub title: String,
    pub node_id: String,
    pub detail: String,
    pub tag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalVarDto {
    pub name: String,
    pub type_str: String,
    pub bytes: u32,
    pub file: String,
    pub line: usize,
    pub is_static: bool,
    pub section: String,
    pub readers: Vec<String>,
    pub writers: Vec<String>,
    pub is_cross_context: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateMachineStepDto {
    pub state_name: String,
    pub line: usize,
    pub triggered_node_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateMachineTimelineDto {
    pub owner_fn_id: String,
    pub owner_fn_name: String,
    pub switch_expr: String,
    pub steps: Vec<StateMachineStepDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackMetricsDto {
    pub max_stack_bytes: u32,
    pub max_depth: usize,
    pub critical_path_node_ids: Vec<String>,
    pub critical_path_edge_ids: Vec<String>,
    pub large_stack_node_ids: Vec<String>,
    pub recursion_node_ids: Vec<String>,
    pub recursion_edge_ids: Vec<String>,
    pub has_recursion: bool,
    pub runtime_req: String,
    pub os_apis_used: Vec<String>,
    pub stack_kind: String,
    pub budget_stack_bytes: u32,
    pub budget_source_label: String,
    pub budget_usage_percent: f64,
    pub overflow_risk: String,
    pub su_calibrated_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreFileItemDto {
    pub file: String,
    pub abs_path: String,
    pub role: String,
    pub function_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HalInterfaceItemDto {
    pub node: SymbolNodeDto,
    pub called_by: Vec<String>,
    pub via_kind: EdgeKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigMacroDto {
    pub name: String,
    pub default_val: String,
    pub file: String,
    pub purpose: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortingBoundaryDto {
    pub core_files_to_copy: Vec<CoreFileItemDto>,
    pub hal_interfaces_to_replace: Vec<HalInterfaceItemDto>,
    pub globals_used: Vec<GlobalVarDto>,
    pub total_static_ram_bytes: u32,
    pub heap_call_node_ids: Vec<String>,
    pub config_macros: Vec<ConfigMacroDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureChainResponse {
    pub domain_profile: DomainProfile,
    pub root_symbol_id: String,
    pub entry_name: String,
    pub summary: String,
    pub nodes: Vec<SymbolNodeDto>,
    pub edges: Vec<RelationEdgeDto>,
    pub stack_metrics: StackMetricsDto,
    pub porting_boundary: PortingBoundaryDto,
    pub static_flow_outline: Vec<FlowStepDto>,
    pub state_machines: Vec<StateMachineTimelineDto>,
    pub data_relays: Vec<GlobalVarDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallPathDto {
    pub node_ids: Vec<String>,
    pub edge_ids: Vec<String>,
    pub hop_count: usize,
    pub has_async_hop: bool,
    pub total_stack_bytes: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathFinderResponse {
    pub from_symbol_id: String,
    pub to_symbol_id: String,
    pub paths: Vec<CallPathDto>,
    pub nodes: Vec<SymbolNodeDto>,
    pub edges: Vec<RelationEdgeDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortingBundleResponse {
    pub ok: bool,
    pub adapter_file_name: String,
    pub adapter_code: String,
    pub porting_checklist_md: String,
    pub ai_prompt_text: String,
    pub exported_dir: Option<String>,
    pub copied_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeLensItemDto {
    pub symbol_id: String,
    pub name: String,
    pub line_1based: usize,
    pub incoming_call_count: usize,
    pub outgoing_call_count: usize,
    pub callback_trigger_sources: Vec<String>,
    pub self_stack_bytes: u32,
    pub stack_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInitSummary {
    pub workspace_root: String,
    pub domain_profile: DomainProfile,
    pub source_kind: ProjectSourceKind,
    pub active_target: String,
    pub available_targets: Vec<String>,
    pub total_sources: usize,
    pub total_headers: usize,
    pub include_dirs_count: usize,
    pub defines_count: usize,
    pub arch_bits: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexReadyPayload {
    pub domain_profile: DomainProfile,
    pub source_kind: ProjectSourceKind,
    pub total_files: usize,
    pub total_symbols: usize,
    pub total_edges: usize,
    pub cache_hit_count: usize,
    pub elapsed_ms: u64,
    pub active_target: String,
    pub available_targets: Vec<String>,
    pub su_calibrated_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexProgressPayload {
    pub percent: u32,
    pub stage: String,
    pub detail: String,
    pub indexed_files: usize,
    pub total_files: usize,
}

#[derive(Debug, Clone)]
pub struct ResolvedEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: EdgeKind,
    pub relation_type: EdgeRelationType,
    pub label: Option<String>,
    pub registered_at: Option<String>,
    pub call_site_line: Option<usize>,
    pub call_site_file: Option<String>,
    pub call_site_expr: Option<String>,
    pub conditions: Vec<String>,
}

pub fn make_symbol_id(
    rel_file: &str,
    name: &str,
    qualified_name: &str,
    is_static: bool,
    class_name: Option<&str>,
    param_type_sig: &[String],
    is_const_method: bool,
    is_cpp: bool,
) -> String {
    let norm_file = rel_file.replace('\\', "/");
    let sig = param_type_sig.join(",");
    if class_name.is_some() {
        let const_suf = if is_const_method { " const" } else { "" };
        format!("cxx:{}({}){}#{}", qualified_name, sig, const_suf, norm_file)
    } else if is_static {
        if is_cpp && !param_type_sig.is_empty() {
            format!("tu:{}#{}({})", norm_file, name, sig)
        } else {
            format!("tu:{}#{}", norm_file, name)
        }
    } else if is_cpp {
        format!("ext:{}({})#{}", qualified_name, sig, norm_file)
    } else {
        format!("ext:{}#{}", name, norm_file)
    }
}

pub fn make_virtual_symbol_id(label_key: &str) -> String {
    format!("virt:{}", label_key)
}

pub fn is_heap_api(name: &str) -> bool {
    matches!(
        name,
        "malloc"
            | "calloc"
            | "realloc"
            | "free"
            | "pvPortMalloc"
            | "vPortFree"
            | "rt_malloc"
            | "rt_free"
            | "usb_osal_malloc"
            | "usb_osal_free"
            | "tx_byte_allocate"
            | "k_malloc"
            | "k_free"
            | "kmalloc"
            | "kzalloc"
            | "kcalloc"
            | "krealloc"
            | "kfree"
            | "vmalloc"
            | "vzalloc"
            | "vfree"
            | "devm_kmalloc"
            | "devm_kzalloc"
            | "devm_kcalloc"
            | "alloc_pages"
            | "free_pages"
            | "__get_free_pages"
    )
}

pub fn is_os_kernel_api(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.starts_with("xtask")
        || low.starts_with("vtask")
        || low.starts_with("xsemaphore")
        || low.starts_with("xqueue")
        || low.starts_with("osthread")
        || low.starts_with("osmutex")
        || low.starts_with("ossemaphore")
        || low.starts_with("osmessagequeue")
        || low.starts_with("rt_thread_")
        || low.starts_with("rt_sem_")
        || low.starts_with("rt_mutex_")
        || low.starts_with("rt_mq_")
        || low.starts_with("tx_thread_")
        || low.starts_with("tx_semaphore_")
        || low.starts_with("tx_mutex_")
        || low.starts_with("tx_queue_")
        || low.starts_with("k_thread_")
        || low.starts_with("k_sem_")
        || low.starts_with("k_mutex_")
        || low.starts_with("k_msgq_")
        || low.starts_with("usb_osal_")
}
