interface VsCodeApi {
  postMessage: (msg: unknown) => void;
  getState: () => unknown;
  setState: (state: unknown) => void;
}

declare function acquireVsCodeApi(): VsCodeApi;

let cachedApi: VsCodeApi | null = null;

export function getVsCodeApi(): VsCodeApi {
  if (cachedApi) return cachedApi;
  if (typeof acquireVsCodeApi === "function") {
    cachedApi = acquireVsCodeApi();
    return cachedApi;
  }
  cachedApi = {
    postMessage: (msg) => console.log("[FlowSight webview postMessage]", msg),
    getState: () => ({}),
    setState: () => {},
  };
  return cachedApi;
}

export function postToHost(msg: Record<string, unknown>): void {
  getVsCodeApi().postMessage(msg);
}

export function loadWebviewState<T extends Record<string, unknown>>(fallback: T): T {
  try {
    const raw = getVsCodeApi().getState();
    if (raw && typeof raw === "object") {
      return { ...fallback, ...(raw as Partial<T>) };
    }
  } catch {
    // ignore
  }
  return fallback;
}

export function saveWebviewState<T extends Record<string, unknown>>(patch: Partial<T>): void {
  try {
    const prev = getVsCodeApi().getState();
    const base = prev && typeof prev === "object" ? (prev as Record<string, unknown>) : {};
    getVsCodeApi().setState({ ...base, ...patch });
  } catch {
    // ignore
  }
}
