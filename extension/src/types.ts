export type DomainProfile = "EMBEDDED_MCU" | "LINUX_KERNEL" | "GENERAL_CCPP";

export type ProjectSourceKind =
  | "COMPILE_COMMANDS"
  | "LINUX_KBUILD"
  | "CMAKE_STATIC"
  | "QMAKE_PRO"
  | "KEIL_UVPROJX"
  | "IAR_EWP"
  | "EIDE_YML"
  | "MAKEFILE_STATIC"
  | "CPP_PROPERTIES"
  | "INCLUDE_INFERRED";

export type ArchLayer = "APP" | "CORE" | "CALLBACK" | "HAL";

export type EdgeKind =
  | "DIRECT"
  | "OPS_TABLE"
  | "ASYNC_CALLBACK"
  | "WEAK_OVERRIDE"
  | "VIRTUAL_DISPATCH";

export type EdgeRelationType =
  | "CALL"
  | "BIND"
  | "INVOKE_CB"
  | "WEAK_HOOK"
  | "VIRTUAL_CALL";

export type EntryCategory =
  | "ISR"
  | "RTOS_TASK"
  | "MAIN_LOOP"
  | "PUBLIC_API"
  | "CMD_TABLE"
  | "INITCALL"
  | "DRIVER_OPS"
  | "FILE_OPS"
  | "IRQ_WORK_TIMER"
  | "EXPORT_API";

export interface LocalVarDto {
  name: string;
  typeStr: string;
  bytes: number;
  isArray: boolean;
  isVla: boolean;
  isLarge: boolean;
}

export interface SymbolNodeDto {
  id: string;
  name: string;
  qualifiedName: string;
  signature: string;
  file: string;
  absPath: string;
  lineStart: number;
  lineEnd: number;
  nameLine: number;
  nameCol: number;
  layer: ArchLayer;
  isExternal: boolean;
  isStatic: boolean;
  isWeak: boolean;
  isCallback: boolean;
  isIsr: boolean;
  hasStateMachine: boolean;
  stackBytes: number;
  frameOverheadBytes: number;
  stackIsSu?: boolean;
  stackIsDynamic?: boolean;
  paramTypeSig?: string[];
  localVars: LocalVarDto[];
  stackWarnings: string[];
  readsGlobals: string[];
  writesGlobals: string[];
  callsHeap: boolean;
  heapApis: string[];
  snippet: string;
  brief: string;
  candidates: string[];
  unexpandedIncomingCount: number;
  unexpandedOutgoingCount: number;
}

export interface RelationEdgeDto {
  id: string;
  source: string;
  target: string;
  kind: EdgeKind;
  relationType: EdgeRelationType;
  label?: string | null;
  registeredAt?: string | null;
  callSiteLine?: number | null;
  callSiteFile?: string | null;
  callSiteExpr?: string | null;
  conditions: string[];
}

export interface ButterflySliceResponse {
  center: SymbolNodeDto;
  upstreamNodes: SymbolNodeDto[];
  downstreamNodes: SymbolNodeDto[];
  edges: RelationEdgeDto[];
  totalIncoming: number;
  totalOutgoing: number;
}

export interface SymbolRefDto {
  id: string;
  name: string;
  qualifiedName: string;
  file: string;
  absPath: string;
  lineStart: number;
  isIsr: boolean;
  isCallback: boolean;
  layer: ArchLayer;
  accessLines?: number[];
}

export interface GlobalVarInspectionDto {
  name: string;
  typeStr: string;
  bytes: number;
  file: string;
  absPath: string;
  line: number;
  isStatic: boolean;
  writers: SymbolRefDto[];
  readers: SymbolRefDto[];
  hasCrossContextRace: boolean;
  raceSummary?: string | null;
}

export interface TypeFieldLayoutDto {
  name: string;
  typeStr: string;
  baseType?: string;
  offsetBytes: number;
  sizeBytes: number;
  alignBytes: number;
  paddingBeforeBytes: number;
  isPtr: boolean;
  isFnPtr: boolean;
  arrayDims: string[];
  bitfieldBits?: number | null;
  bitOffset?: number | null;
}

export interface MethodDeclSummaryDto {
  name: string;
  qualifiedName: string;
  className: string;
  relFile?: string;
  paramTypeSig: string[];
  minArity: number;
  maxArity: number;
  isConst: boolean;
  isVirtual: boolean;
  isPureVirtual: boolean;
  isOverride: boolean;
  isFinal: boolean;
  isStatic: boolean;
  isSignal?: boolean;
  isSlot?: boolean;
  lineStart: number;
  signature: string;
}

export interface TypeLayoutDto {
  name: string;
  kind: string;
  totalBytes: number;
  alignBytes: number;
  tailPaddingBytes: number;
  archBits: number;
  abiLabel?: string;
  file?: string;
  absPath?: string;
  line?: number;
  isPacked?: boolean;
  optimizedTotalBytes?: number | null;
  baseClasses: string[];
  derivedClasses: string[];
  fields: TypeFieldLayoutDto[];
  methods: MethodDeclSummaryDto[];
  usedBy: SymbolRefDto[];
  usedByTotal?: number;
}

export interface HistoryEntryDto {
  kind: "FUNCTION" | "GLOBAL_VAR" | "TYPE_DEF";
  id: string;
  label: string;
}

export interface PinnedSymbolDto {
  id: string;
  name: string;
  qualifiedName?: string;
  file: string;
}

export interface HoverInfoDto {
  kind: string;
  title: string;
  markdown: string;
  symbolId?: string;
}

export interface CursorResolveResponse {
  focusSymbol: SymbolNodeDto | null;
  enclosingSymbol?: SymbolNodeDto | null;
  matchedBy: string;
  entityKind?: "FUNCTION" | "GLOBAL_VAR" | "TYPE_DEF" | "NONE";
  globalVarInfo?: GlobalVarInspectionDto | null;
  typeLayoutInfo?: TypeLayoutDto | null;
}

export interface FeatureEntryDto {
  id: string;
  name: string;
  displayName: string;
  category: EntryCategory;
  entryNodeId: string;
  summary: string;
  file: string;
  lineStart: number;
  rtosAllocatedStackBytes?: number | null;
  nodeCount: number;
}

export interface FlowStepDto {
  id: string;
  stage: string;
  title: string;
  nodeId: string;
  detail: string;
  tag: string;
}

export interface GlobalVarDto {
  name: string;
  typeStr: string;
  bytes: number;
  file: string;
  line: number;
  isStatic: boolean;
  section: string;
  readers: string[];
  writers: string[];
  isCrossContext: boolean;
}

export interface StateMachineStepDto {
  stateName: string;
  line: number;
  triggeredNodeIds: string[];
}

export interface StateMachineTimelineDto {
  ownerFnId: string;
  ownerFnName: string;
  switchExpr: string;
  steps: StateMachineStepDto[];
}

export interface StackMetricsDto {
  maxStackBytes: number;
  maxDepth: number;
  criticalPathNodeIds: string[];
  criticalPathEdgeIds: string[];
  largeStackNodeIds: string[];
  recursionNodeIds: string[];
  recursionEdgeIds: string[];
  hasRecursion: boolean;
  runtimeReq: string;
  osApisUsed: string[];
  stackKind: string;
  budgetStackBytes: number;
  budgetSourceLabel: string;
  budgetUsagePercent: number;
  overflowRisk: string;
  suCalibratedCount: number;
}

export interface CoreFileItemDto {
  file: string;
  absPath: string;
  role: string;
  functionCount: number;
}

export interface HalInterfaceItemDto {
  node: SymbolNodeDto;
  calledBy: string[];
  viaKind: EdgeKind;
}

export interface ConfigMacroDto {
  name: string;
  defaultVal: string;
  file: string;
  purpose: string;
}

export interface PortingBoundaryDto {
  coreFilesToCopy: CoreFileItemDto[];
  halInterfacesToReplace: HalInterfaceItemDto[];
  globalsUsed: GlobalVarDto[];
  totalStaticRamBytes: number;
  heapCallNodeIds: string[];
  configMacros: ConfigMacroDto[];
}

export interface FeatureChainResponse {
  domainProfile: DomainProfile;
  rootSymbolId: string;
  entryName: string;
  summary: string;
  nodes: SymbolNodeDto[];
  edges: RelationEdgeDto[];
  stackMetrics: StackMetricsDto;
  portingBoundary: PortingBoundaryDto;
  staticFlowOutline: FlowStepDto[];
  stateMachines: StateMachineTimelineDto[];
  dataRelays: GlobalVarDto[];
}

export interface CallPathDto {
  nodeIds: string[];
  edgeIds: string[];
  hopCount: number;
  hasAsyncHop: boolean;
  totalStackBytes: number;
}

export interface PathFinderResponse {
  fromSymbolId: string;
  toSymbolId: string;
  paths: CallPathDto[];
  nodes: SymbolNodeDto[];
  edges: RelationEdgeDto[];
}

export interface PortingBundleResponse {
  ok: boolean;
  adapterFileName: string;
  adapterCode: string;
  portingChecklistMd: string;
  aiPromptText: string;
  exportedDir?: string | null;
  copiedFiles: string[];
}

export interface CodeLensItemDto {
  symbolId: string;
  name: string;
  line1Based: number;
  incomingCallCount: number;
  outgoingCallCount: number;
  callbackTriggerSources: string[];
  selfStackBytes: number;
  stackWarning?: string | null;
}

export interface WorkspaceInitSummary {
  workspaceRoot: string;
  domainProfile: DomainProfile;
  sourceKind: ProjectSourceKind;
  activeTarget: string;
  availableTargets: string[];
  totalSources: number;
  totalHeaders: number;
  includeDirsCount: number;
  definesCount: number;
  archBits: number;
}

export interface IndexReadyPayload {
  domainProfile: DomainProfile;
  sourceKind: ProjectSourceKind;
  totalFiles: number;
  totalSymbols: number;
  totalEdges: number;
  cacheHitCount: number;
  elapsedMs: number;
  activeTarget: string;
  availableTargets: string[];
  suCalibratedCount: number;
}

export interface IndexProgressPayload {
  percent: number;
  stage: string;
  detail: string;
  indexedFiles: number;
  totalFiles: number;
}

export interface LspHintItem {
  name: string;
  qualifiedName?: string;
  filePath: string;
  relFile?: string;
  line1Based: number;
  callSiteLine1Based?: number;
  direction?: "incoming" | "outgoing" | "subtype";
  detail?: string;
}

