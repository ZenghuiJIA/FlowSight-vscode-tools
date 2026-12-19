import { ChildProcessWithoutNullStreams, spawn } from "node:child_process";
import * as fs from "node:fs";
import * as path from "node:path";
import * as vscode from "vscode";
import { expandConfiguredDaemonPath } from "./cursorHelpers";
import { encodeRpcFrame, extractFramesFromChunks } from "./rpcFraming";
import { IndexProgressPayload, IndexReadyPayload } from "./types";

export { expandConfiguredDaemonPath };

interface PendingRequest {
  method: string;
  resolve: (value: unknown) => void;
  reject: (reason?: unknown) => void;
  timer: NodeJS.Timeout;
}

const LONG_INDEXING_METHODS = new Set([
  "workspace/initialize",
  "workspace/switchTarget",
  "workspace/synthesizeCompileCommands",
]);

function isExecutableRegularFile(cand: string): boolean {
  try {
    return fs.existsSync(cand) && fs.statSync(cand).isFile();
  } catch {
    return false;
  }
}

function formatSpawnFailureDetail(
  errOrCode: unknown,
  signal?: NodeJS.Signals | null,
  binPath?: string
): string {
  const raw = String(errOrCode ?? "");
  if (raw.includes("EACCES")) {
    return `Permission denied (EACCES) spawning flowsightd${binPath ? ` (${binPath})` : ""}. Ensure executable permissions (chmod +x) or set "flowsight.daemonPath".`;
  }
  if (process.platform === "darwin" && signal === "SIGKILL") {
    return `flowsightd was killed by macOS (SIGKILL / Gatekeeper quarantine)${binPath ? `: ${binPath}` : ""}. Run \`xattr -d com.apple.quarantine "${binPath ?? "flowsightd"}"\` or configure "flowsight.daemonPath".`;
  }
  return raw;
}

export class DaemonClient implements vscode.Disposable {
  private proc: ChildProcessWithoutNullStreams | null = null;
  private lastBinPath = "";
  private chunks: Buffer[] = [];
  private bufferedLen = 0;
  private nextId = 1;
  private pending = new Map<number, PendingRequest>();
  private disposed = false;
  private shutdownPromise: Promise<void> | null = null;
  private restartCount = 0;
  private consecutiveTimeouts = 0;
  private activeIndexingCount = 0;
  private lastActivityAt = 0;
  private restartTimer: NodeJS.Timeout | null = null;

  public readonly output: vscode.OutputChannel;

  private readonly _onProgress = new vscode.EventEmitter<IndexProgressPayload>();
  public readonly onProgress = this._onProgress.event;

  private readonly _onReady = new vscode.EventEmitter<IndexReadyPayload>();
  public readonly onReady = this._onReady.event;

  private readonly _onDidRestart = new vscode.EventEmitter<void>();
  public readonly onDidRestart = this._onDidRestart.event;

  private readonly _onOffline = new vscode.EventEmitter<string>();
  public readonly onOffline = this._onOffline.event;

  private offlineReason: string | null = null;

  constructor(private readonly extensionPath: string) {
    this.output = vscode.window.createOutputChannel("FlowSight");
  }

  public isOffline(): boolean {
    return this.offlineReason !== null;
  }

  public resetRestartBudget(): void {
    this.restartCount = 0;
    this.consecutiveTimeouts = 0;
    this.offlineReason = null;
  }

  public showOutput(): void {
    this.output.show(true);
  }

  public forceRestart(): void {
    if (this.disposed) {
      return;
    }
    this.resetRestartBudget();
    if (this.restartTimer) {
      clearTimeout(this.restartTimer);
      this.restartTimer = null;
    }
    const oldProc = this.proc;
    this.proc = null;
    this.activeIndexingCount = 0;
    for (const [id, req] of this.pending.entries()) {
      clearTimeout(req.timer);
      req.reject(new Error("Daemon restarting"));
      this.pending.delete(id);
    }
    if (oldProc && !oldProc.killed) {
      this.terminateProcess(oldProc);
    }
    try {
      this.ensureStarted();
      this._onDidRestart.fire();
    } catch (err) {
      this.offlineReason = String(err);
      this.log(`forceRestart failed: ${this.offlineReason}`);
      this._onOffline.fire(this.offlineReason);
      throw err;
    }
  }

  public log(line: string): void {
    const ts = new Date().toISOString().slice(11, 19);
    this.output.appendLine(`[${ts}] ${line}`);
  }

  public resolveBinaryPath(): string {
    const rawCustom = vscode.workspace
      .getConfiguration("flowsight")
      .get<string>("daemonPath", "")
      .trim();
    const wsRoot = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
    if (rawCustom) {
      const expanded = expandConfiguredDaemonPath(rawCustom, wsRoot);
      if (!isExecutableRegularFile(expanded)) {
        throw new Error(
          `Configured "flowsight.daemonPath" (${expanded || rawCustom}) not found or is a directory. Please point it to a valid flowsightd executable.`
        );
      }
      if (process.platform !== "win32") {
        try {
          fs.chmodSync(expanded, 0o755);
        } catch {
          // may be read-only system path with +x already set
        }
      }
      return expanded;
    }

    const exe = process.platform === "win32" ? "flowsightd.exe" : "flowsightd";
    const platKey = `${process.platform}-${process.arch}`;
    const candidates = [
      path.join(this.extensionPath, "bin", platKey, exe),
      path.join(this.extensionPath, "bin", exe),
    ];

    // Only probe parent Cargo target dirs when running inside the FlowSight development repository
    const devCargoToml = path.join(this.extensionPath, "..", "Cargo.toml");
    if (fs.existsSync(devCargoToml)) {
      candidates.push(
        path.join(this.extensionPath, "..", "target", "release", exe),
        path.join(this.extensionPath, "..", "target", "debug", exe)
      );
    }

    for (const cand of candidates) {
      if (isExecutableRegularFile(cand)) {
        if (process.platform !== "win32") {
          try {
            fs.chmodSync(cand, 0o755);
          } catch {
            // ignore on read-only Nix/system dirs
          }
        }
        return cand;
      }
    }
    throw new Error(
      `FlowSight daemon binary (${exe}) not found in extension/bin/${platKey}/. Set "flowsight.daemonPath" in Settings if using a custom build.`
    );
  }

  public ensureStarted(): void {
    if (this.disposed) {
      throw new Error("DaemonClient disposed");
    }
    if (
      this.proc &&
      !this.proc.killed &&
      !this.proc.stdin.destroyed &&
      this.proc.stdin.writable
    ) {
      return;
    }
    const binPath = this.resolveBinaryPath();
    this.lastBinPath = binPath;
    this.log(`Starting flowsightd: ${binPath} --parent-pid ${process.pid}`);
    const child = spawn(binPath, ["--parent-pid", String(process.pid)], {
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    });
    this.proc = child;
    this.offlineReason = null;
    this.chunks = [];
    this.bufferedLen = 0;
    this.consecutiveTimeouts = 0;
    this.lastActivityAt = Date.now();

    child.on("error", (err) => {
      if (this.proc !== child) {
        return;
      }
      const detail = formatSpawnFailureDetail(err, null, binPath);
      this.log(`flowsightd spawn error: ${detail}`);
      this.proc = null;
      this.activeIndexingCount = 0;
      this.offlineReason = detail;
      this._onOffline.fire(this.offlineReason);
      for (const [id, req] of this.pending.entries()) {
        clearTimeout(req.timer);
        req.reject(new Error(detail));
        this.pending.delete(id);
      }
    });

    child.stdin.on("error", (err) => {
      if (this.proc !== child) {
        return;
      }
      this.log(`flowsightd stdin error: ${String(err)}`);
    });

    child.stdout.on("data", (chunk: Buffer) => {
      if (this.proc !== child) {
        return;
      }
      this.lastActivityAt = Date.now();
      this.chunks.push(chunk);
      this.bufferedLen += chunk.length;
      this.drainMessages();
    });

    child.stderr.on("data", (chunk: Buffer) => {
      if (this.proc !== child) {
        return;
      }
      this.lastActivityAt = Date.now();
      const msg = chunk.toString("utf8").trim();
      if (msg) {
        this.log(`[stderr] ${msg}`);
      }
    });

    child.on("exit", (code, signal) => {
      if (this.proc !== child) {
        return;
      }
      this.proc = null;
      this.activeIndexingCount = 0;
      this.log(`flowsightd exited (code=${code}, signal=${signal})`);
      const exitReason =
        process.platform === "darwin" && signal === "SIGKILL"
          ? formatSpawnFailureDetail(`code=${code}`, signal, this.lastBinPath)
          : `flowsightd exited unexpectedly (code=${code}, signal=${signal})`;

      for (const [id, req] of this.pending.entries()) {
        clearTimeout(req.timer);
        req.reject(new Error(exitReason));
        this.pending.delete(id);
      }

      // Do not loop-restart if macOS Gatekeeper SIGKILLed an unsigned/quarantined binary
      const blockedByGatekeeper = process.platform === "darwin" && signal === "SIGKILL";
      if (!this.disposed && !blockedByGatekeeper && this.restartCount < 3) {
        this.restartCount++;
        const delayMs = this.restartCount * 1000;
        this.log(`Scheduling automatic restart #${this.restartCount} in ${delayMs}ms...`);
        this.restartTimer = setTimeout(() => {
          this.restartTimer = null;
          if (this.disposed) return;
          try {
            this.ensureStarted();
            this._onDidRestart.fire();
          } catch (err) {
            this.offlineReason = String(err);
            this._onOffline.fire(this.offlineReason);
            this.log(`Restart failed: ${String(err)}`);
          }
        }, delayMs);
      } else if (!this.disposed) {
        this.offlineReason = blockedByGatekeeper
          ? exitReason
          : `flowsightd repeatedly exited (code=${code}, signal=${signal}). Click Reindex to retry.`;
        this._onOffline.fire(this.offlineReason);
      }
    });
  }

  private terminateProcess(procRef: ChildProcessWithoutNullStreams): void {
    try {
      if (!procRef.killed) {
        procRef.kill();
      }
    } catch {
      // ignore
    }
    if (process.platform !== "win32") {
      setTimeout(() => {
        try {
          if (procRef.exitCode === null && procRef.signalCode === null) {
            procRef.kill("SIGKILL");
          }
        } catch {
          // ignore
        }
      }, 250).unref?.();
    }
  }

  private drainMessages(): void {
    if (this.chunks.length === 0) return;
    const { messages, remainder, errors } = extractFramesFromChunks(this.chunks, this.bufferedLen);
    this.chunks = remainder.length > 0 ? [remainder] : [];
    this.bufferedLen = remainder.length;
    for (const err of errors) {
      this.log(`Malformed JSON frame from daemon: ${err}`);
    }
    for (const msg of messages) {
      this.consecutiveTimeouts = 0;
      this.handleMessage(msg as Record<string, unknown>);
    }
  }

  private handleMessage(msg: Record<string, unknown>): void {
    if (typeof msg.method === "string" && msg.id === undefined) {
      if (msg.method === "flowsight/indexProgress") {
        this._onProgress.fire(msg.params as IndexProgressPayload);
      } else if (msg.method === "flowsight/indexReady") {
        const ready = msg.params as IndexReadyPayload;
        this.restartCount = 0;
        this.log(
          `Index ready: [${ready.domainProfile} · ${ready.sourceKind}] ${ready.totalFiles} files, ${ready.totalSymbols} symbols, ${ready.totalEdges} edges, cacheHits=${ready.cacheHitCount}, ${ready.elapsedMs}ms`
        );
        this._onReady.fire(ready);
      }
      return;
    }

    if (typeof msg.id === "number") {
      const pending = this.pending.get(msg.id);
      if (!pending) {
        return;
      }
      this.pending.delete(msg.id);
      clearTimeout(pending.timer);
      if (msg.error) {
        const errObj = msg.error as { message?: string };
        pending.reject(new Error(errObj.message || "RPC Error"));
      } else {
        pending.resolve(msg.result);
      }
    }
  }

  public notify(method: string, params: Record<string, unknown>): void {
    if (this.disposed || !this.proc || this.proc.killed || !this.proc.stdin.writable) {
      return;
    }
    const frame = encodeRpcFrame({ jsonrpc: "2.0", method, params });
    try {
      this.proc.stdin.write(frame);
    } catch {
      // ignore
    }
  }

  public request<T>(method: string, params: Record<string, unknown>, timeoutMs = 10000): Promise<T> {
    if (this.disposed) {
      return Promise.reject(new Error("DaemonClient disposed"));
    }
    if (this.offlineReason && method !== "workspace/initialize") {
      return Promise.reject(new Error(this.offlineReason));
    }
    try {
      this.ensureStarted();
    } catch (err) {
      this.offlineReason = String(err);
      this._onOffline.fire(this.offlineReason);
      return Promise.reject(err);
    }
    const id = this.nextId++;
    const frame = encodeRpcFrame({
      jsonrpc: "2.0",
      id,
      method,
      params,
    });

    const isBestEffort =
      method === "hover/getSymbolInfo" || method === "codelens/getFileSummary";
    const isLongIndexing = LONG_INDEXING_METHODS.has(method);
    if (isLongIndexing) {
      this.activeIndexingCount++;
    }

    let settled = false;
    const releaseIndexing = () => {
      if (settled) return;
      settled = true;
      if (isLongIndexing) {
        this.activeIndexingCount = Math.max(0, this.activeIndexingCount - 1);
      }
    };

    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        releaseIndexing();
        this.notify("$/cancelRequest", { id });

        // Never kill `flowsightd` due to short read-RPC timeouts while initial/target indexing
        // is actively running or while the daemon recently emitted progress/responses!
        const recentlyActive = Date.now() - this.lastActivityAt < 10000;
        const canCountTowardHang =
          !isBestEffort && (isLongIndexing || (this.activeIndexingCount === 0 && !recentlyActive));

        if (canCountTowardHang) {
          this.consecutiveTimeouts += 1;
          if (this.consecutiveTimeouts >= 3 && !this.disposed && this.proc) {
            this.log(
              `Daemon appears hung (${this.consecutiveTimeouts} consecutive unresponsive timeouts); forcing restart...`
            );
            this.consecutiveTimeouts = 0;
            this.terminateProcess(this.proc);
          }
        }
        reject(new Error(`RPC timeout (${timeoutMs}ms): ${method}`));
      }, timeoutMs);

      this.pending.set(id, {
        method,
        resolve: (v: unknown) => {
          releaseIndexing();
          resolve(v as T);
        },
        reject: (reason?: unknown) => {
          releaseIndexing();
          reject(reason);
        },
        timer,
      });

      this.proc?.stdin.write(frame, (err) => {
        if (err) {
          clearTimeout(timer);
          this.pending.delete(id);
          releaseIndexing();
          reject(err);
        }
      });
    });
  }

  public shutdownGracefully(timeoutMs = 1500): Promise<void> {
    if (this.shutdownPromise) {
      return this.shutdownPromise;
    }
    this.disposed = true;
    if (this.restartTimer) {
      clearTimeout(this.restartTimer);
      this.restartTimer = null;
    }
    for (const req of this.pending.values()) {
      clearTimeout(req.timer);
      req.reject(new Error("Disposed"));
    }
    this.pending.clear();
    this.activeIndexingCount = 0;

    const procRef = this.proc;
    this.proc = null;

    if (!procRef || procRef.killed || procRef.exitCode !== null) {
      this.shutdownPromise = Promise.resolve();
      return this.shutdownPromise;
    }

    this.shutdownPromise = new Promise<void>((resolve) => {
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        clearTimeout(killTimer);
        resolve();
      };
      procRef.once("exit", finish);
      const killTimer = setTimeout(() => {
        this.terminateProcess(procRef);
        finish();
      }, timeoutMs);
      try {
        const frame = encodeRpcFrame({ jsonrpc: "2.0", id: 0, method: "shutdown", params: {} });
        procRef.stdin.write(frame, () => {
          try {
            procRef.stdin.end();
          } catch {
            // ignore
          }
        });
      } catch {
        this.terminateProcess(procRef);
        finish();
      }
    });

    return this.shutdownPromise;
  }

  public dispose(): void {
    void this.shutdownGracefully(1200).finally(() => {
      this._onProgress.dispose();
      this._onReady.dispose();
      this._onDidRestart.dispose();
      this._onOffline.dispose();
      this.output.dispose();
    });
  }
}
