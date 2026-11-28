import type { Bridge, Data } from "./ui";
// MCP Apps 2026-01-26 JSON-RPC subset, matching ext-apps 2.0.4's wire protocol.
// The parent window is the sandbox bridge; '*' supports hosts with opaque origins.
export class App implements Bridge {
  ontoolinput?: (input: Data) => void;
  ontoolresult?: (result: Data) => void;
  onhostcontextchanged?: (context: Data) => void;
  ontoolcancelled?: () => void;
  private context: Data = {};
  private next = 0;
  private connected = false;
  private observer?: ResizeObserver;
  private pending = new Map<number, { resolve: (v: any) => void; reject: (e: Error) => void; timer: ReturnType<typeof setTimeout> }>();
  constructor(private info: { name: string; version: string }, private capabilities: Data = {}) {}
  private post(message: Data) { window.parent.postMessage({ jsonrpc: "2.0", ...message }, "*"); }
  private request(method: string, params: Data): Promise<any> {
    const id = ++this.next;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.pending.delete(id); reject(Error("Host request timed out")); }, 30000);
      this.pending.set(id, { resolve, reject, timer });
      this.post({ id, method, params });
    });
  }
  private receive = (event: MessageEvent) => {
    if (event.source !== window.parent) return;
    const m = event.data;
    if (!m || m.jsonrpc !== "2.0") return;
    if (typeof m.method === "string") {
      if (m.id !== undefined) {
        if (m.method === "ping" || m.method === "ui/resource-teardown") {
          this.post({ id: m.id, result: {} });
          if (m.method === "ui/resource-teardown") this.close();
        } else this.post({ id: m.id, error: { code: -32601, message: "Method not supported" } });
        return;
      }
      const p = m.params;
      if (!p || typeof p !== "object" || Array.isArray(p)) return;
      if (m.method === "ui/notifications/tool-input") this.ontoolinput?.(p);
      if (m.method === "ui/notifications/tool-result") this.ontoolresult?.(p);
      if (m.method === "ui/notifications/tool-cancelled") this.ontoolcancelled?.();
      if (m.method === "ui/notifications/host-context-changed") {
        this.context = { ...this.context, ...p };
        this.onhostcontextchanged?.(p);
      }
      return;
    }
    const pending = this.pending.get(m.id);
    if (!pending || (("result" in m) === ("error" in m))) return;
    clearTimeout(pending.timer);
    this.pending.delete(m.id);
    m.error ? pending.reject(Error("Host request failed")) : pending.resolve(m.result);
  };
  async connect() {
    if (this.connected) throw Error("Already connected");
    this.connected = true;
    window.addEventListener("message", this.receive);
    try {
      const r = await this.request("ui/initialize", { appInfo: this.info, appCapabilities: this.capabilities, protocolVersion: "2026-01-26" });
      if (r?.protocolVersion !== "2026-01-26" || !r.hostContext || !r.hostCapabilities) throw Error("Invalid initialize result");
      this.context = r.hostContext;
      this.post({ method: "ui/notifications/initialized" });
      if (typeof ResizeObserver !== "undefined") {
        this.observer = new ResizeObserver(() => this.post({ method: "ui/notifications/size-changed", params: { height: document.documentElement.scrollHeight, width: document.documentElement.scrollWidth } }));
        this.observer.observe(document.documentElement);
      }
    } catch (error) { this.close(); throw error; }
  }
  close() {
    window.removeEventListener("message", this.receive);
    this.observer?.disconnect();
    for (const p of this.pending.values()) { clearTimeout(p.timer); p.reject(Error("Bridge closed")); }
    this.pending.clear();
    this.connected = false;
  }
  getHostContext() { return this.context; }
  callServerTool(p: { name: string; arguments: Data }) { return this.request("tools/call", p); }
  updateModelContext(p: { content: { type: "text"; text: string }[] }) { return this.request("ui/update-model-context", p); }
  sendMessage(p: { role: "user"; content: { type: "text"; text: string }[] }) { return this.request("ui/message", p); }
  requestDisplayMode(p: { mode: "inline" | "fullscreen" }) { return this.request("ui/request-display-mode", p); }
}
