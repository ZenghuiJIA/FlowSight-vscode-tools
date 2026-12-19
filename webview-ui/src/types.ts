export type DomainProfile = "EMBEDDED_MCU" | "LINUX_KERNEL" | "GENERAL_CCPP";
export type ArchLayer = "APP" | "CORE" | "CALLBACK" | "HAL";
export type EdgeKind = "DIRECT" | "OPS_TABLE" | "ASYNC_CALLBACK" | "WEAK_OVERRIDE" | "VIRTUAL_DISPATCH";
export type EdgeRelationType = "CALL" | "BIND" | "INVOKE_CB" | "WEAK_HOOK" | "VIRTUAL_CALL";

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

export interface PortingBoundaryDto {
  coreFilesToCopy: CoreFileItemDto[];
  halInterfacesToReplace: HalInterfaceItemDto[];
  globalsUsed: GlobalVarDto[];
  totalStaticRamBytes: number;
  heapCallNodeIds: string[];
  configMacros: ConfigMacroDto[];
}

export interface FlowStepDto {
  id: string;
  stage: string;
  title: string;
  nodeId: string;
  detail: string;
  tag: string;
}

export interface StateMachineTimelineDto {
  ownerFnId: string;
  ownerFnName: string;
  switchExpr: string;
  steps: { stateName: string; line: number; triggeredNodeIds: string[] }[];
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

export interface IndexReadyPayload {
  domainProfile: DomainProfile;
  sourceKind: string;
  totalFiles: number;
  totalSymbols: number;
  totalEdges: number;
  cacheHitCount: number;
  elapsedMs: number;
  activeTarget: string;
  availableTargets: string[];
  suCalibratedCount: number;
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

export interface IndexProgressPayload {
  percent: number;
  stage: string;
  detail: string;
  indexedFiles: number;
  totalFiles: number;
}

export interface PinnedSymbolItem {
  id: string;
  name: string;
  qualifiedName?: string;
  file: string;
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

export interface HistoryEntryItem {
  kind: "FUNCTION" | "GLOBAL_VAR" | "TYPE_DEF";
  id: string;
  label: string;
}

export interface HostStatePayload {
  uiMode: "LIVE_BUTTERFLY" | "STUDIO";
  locked: boolean;
  canGoBack: boolean;
  canGoForward: boolean;
  historyEntries?: HistoryEntryItem[];
  historyIndex?: number;
  returnUiModeAfterInspect?: "LIVE_BUTTERFLY" | "STUDIO" | null;
  includeBindEdges: boolean;
  upstreamDepth?: number;
  downstreamDepth?: number;
  enclosingSymbolId: string | null;
  matchedBy: string;
  activeEntityKind?: "FUNCTION" | "GLOBAL_VAR" | "TYPE_DEF";
  globalVarInfo?: GlobalVarInspectionDto | null;
  typeLayoutInfo?: TypeLayoutDto | null;
  butterfly: ButterflySliceResponse | null;
  studio: FeatureChainResponse | null;
  studioSuText?: string;
  studioBudgetOverride?: number | null;
  studioManualPositions?: Record<string, { x: number; y: number }>;
  readyInfo: IndexReadyPayload | null;
  progressInfo?: IndexProgressPayload | null;
  errorMessage?: string | null;
  pinnedSymbols?: PinnedSymbolItem[];
  lspHints?: {
    centerSymbolId: string;
    lspOutgoingHints: LspHintItem[];
    lspIncomingHints: LspHintItem[];
  } | null;
  isBottomDocked: boolean;
  expandedUpstreamIds?: string[];
  expandedDownstreamIds?: string[];
  noisePatterns?: string[];
  hideNoiseByDefault?: boolean;
  excludeExternal?: boolean;
  excludedDirs?: string[];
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
