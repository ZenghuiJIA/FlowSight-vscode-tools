import { ChildProcessWithoutNullStreams, spawn } from "node:child_process";
import * as fs from "node:fs";
import * as path from "node:path";
import * as vscode from "vscode";
import { IndexProgressPayload, IndexReadyPayload } from "./types";
import { extractFramesFromChunks } from "./rpcFraming";

interface PendingRequest {
  resolve: (value: unknown) => void;
  reject: (reason?: unknown) => void;
  timer: NodeJS.Timeout;
}

export class DaemonClient implements vscode.Disposable {
  private proc: ChildProcessWithoutNullStreams | null = null;
  private chunks: Buffer[] = [];
  private bufferedLen = 0;
  private nextId = 1;
  private pending = new Map<number, PendingRequest>();
  private disposed = false;
  private restartCount = 0;
  private consecutiveTimeouts = 0;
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
    this.resetRestartBudget();
    if (this.restartTimer) {
      clearTimeout(this.restartTimer);
      this.restartTimer = null;
    }
    const oldProc = this.proc;
    this.proc = null;
    for (const [id, req] of this.pending.entries()) {
      clearTimeout(req.timer);
      req.reject(new Error("Daemon restarting"));
      this.pending.delete(id);
    }
    if (oldProc && !oldProc.killed) {
      try {
        oldProc.kill();
      } catch {
        // ignore
      }
    }
    this.ensureStarted();
    this._onDidRestart.fire();
  }

  public log(line: string): void {
    const ts = new Date().toISOString().slice(11, 19);
    this.output.appendLine(`[${ts}] ${line}`);
  }

  public resolveBinaryPath(): string {
    const customPath = vscode.workspace
      .getConfiguration("flowsight")
      .get<string>("daemonPath", "")
      .trim();
    if (customPath && fs.existsSync(customPath)) {
      return customPath;
    }
    const exe = process.platform === "win32" ? "flowsightd.exe" : "flowsightd";
    const platKey = `${process.platform}-${process.arch}`;
    const candidates = [
      path.join(this.extensionPath, "bin", platKey, exe),
      path.join(this.extensionPath, "bin", exe),
      path.join(this.extensionPath, "..", "target", "release", exe),
      path.join(this.extensionPath, "..", "target", "debug", exe),
    ];
    for (const cand of candidates) {
      if (fs.existsSync(cand)) {
        if (process.platform !== "win32") {
          try {
            fs.chmodSync(cand, 0o755);
          } catch {
            // ignore
          }
        }
        return cand;
      }
    }
    throw new Error(
      `FlowSight daemon binary (${exe}) not found in extension/bin/${platKey}/ or target/release/. Set "flowsight.daemonPath" in Settings if using a custom build.`
    );
  }

  public ensureStarted(): void {
    if (this.proc && !this.proc.killed && !this.proc.stdin.destroyed && this.proc.stdin.writable) {
      return;
    }
    const binPath = this.resolveBinaryPath();
    this.log(`Starting flowsightd: ${binPath}`);
    const child = spawn(binPath, [], {
      stdio: ["pipe", "pipe", "pipe"],
    });
    this.proc = child;
    this.offlineReason = null;
    this.chunks = [];
    this.bufferedLen = 0;
    this.consecutiveTimeouts = 0;

    child.on("error", (err) => {
      if (this.proc !== child) {
        return;
      }
      this.log(`flowsightd spawn error: ${String(err)}`);
      this.proc = null;
      this.offlineReason = String(err);
      this._onOffline.fire(this.offlineReason);
      for (const [id, req] of this.pending.entries()) {
        clearTimeout(req.timer);
        req.reject(err);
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
      this.chunks.push(chunk);
      this.bufferedLen += chunk.length;
      this.drainMessages();
    });

    child.stderr.on("data", (chunk: Buffer) => {
      if (this.proc !== child) {
        return;
      }
      const msg = chunk.toString("utf8").trim();
      if (msg) {
        this.log(`[stderr] ${msg}`);
      }
    });

    child.on("exit", (code, signal) => {
      if (this.proc !== child) {
        // Stale exit event from a previously killed/replaced daemon instance — ignore!
        return;
      }
      this.proc = null;
      this.log(`flowsightd exited (code=${code}, signal=${signal})`);
      for (const [id, req] of this.pending.entries()) {
        clearTimeout(req.timer);
        req.reject(new Error("flowsightd exited unexpectedly"));
        this.pending.delete(id);
      }

      if (!this.disposed && this.restartCount < 3) {
        this.restartCount++;
        const delayMs = this.restartCount * 1000;
        this.log(`Scheduling automatic restart #${this.restartCount} in ${delayMs}ms...`);
        this.restartTimer = setTimeout(() => {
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
        this.offlineReason = `flowsightd repeatedly exited (code=${code}, signal=${signal}). Click Reindex to retry.`;
        this._onOffline.fire(this.offlineReason);
      }
    });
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
    if (this.disposed || !this.proc || this.proc.killed) {
      return;
    }
    const payload = JSON.stringify({ jsonrpc: "2.0", method, params });
    const frame = `Content-Length: ${Buffer.byteLength(payload, "utf8")}\r\n\r\n${payload}`;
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
    const payload = JSON.stringify({
      jsonrpc: "2.0",
      id,
      method,
      params,
    });
    const frame = `Content-Length: ${Buffer.byteLength(payload, "utf8")}\r\n\r\n${payload}`;

    const isBestEffort =
      method === "hover/getSymbolInfo" || method === "codelens/getFileSummary";

    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        this.notify("$/cancelRequest", { id });
        if (!isBestEffort) {
          this.consecutiveTimeouts += 1;
          if (this.consecutiveTimeouts >= 3 && !this.disposed && this.proc) {
            this.log(`Daemon appears hung (${this.consecutiveTimeouts} consecutive timeouts); forcing restart...`);
            this.consecutiveTimeouts = 0;
            try {
              this.proc.kill();
            } catch {
              // ignore
            }
          }
        }
        reject(new Error(`RPC timeout (${timeoutMs}ms): ${method}`));
      }, timeoutMs);

      this.pending.set(id, {
        resolve: resolve as (v: unknown) => void,
        reject,
        timer,
      });

      this.proc?.stdin.write(frame, (err) => {
        if (err) {
          clearTimeout(timer);
          this.pending.delete(id);
          reject(err);
        }
      });
    });
  }

  public async shutdownGracefully(timeoutMs = 1500): Promise<void> {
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
    const procRef = this.proc;
    this.proc = null;
    if (procRef && !procRef.killed) {
      await new Promise<void>((resolve) => {
        let done = false;
        const finish = () => {
          if (done) return;
          done = true;
          clearTimeout(killTimer);
          resolve();
        };
        procRef.once("exit", finish);
        const killTimer = setTimeout(() => {
          try {
            if (!procRef.killed) procRef.kill();
          } catch {
            // ignore
          }
          finish();
        }, timeoutMs);
        try {
          const shutdownPayload = JSON.stringify({ jsonrpc: "2.0", id: 0, method: "shutdown", params: {} });
          const frame = `Content-Length: ${Buffer.byteLength(shutdownPayload, "utf8")}\r\n\r\n${shutdownPayload}`;
          procRef.stdin.write(frame);
        } catch {
          try {
            if (!procRef.killed) procRef.kill();
          } catch {
            // ignore
          }
          finish();
        }
      });
    }
  }

  public dispose(): void {
    if (!this.disposed) {
      void this.shutdownGracefully(300);
    }
    this._onProgress.dispose();
    this._onReady.dispose();
    this._onDidRestart.dispose();
    this._onOffline.dispose();
    this.output.dispose();
  }
}
