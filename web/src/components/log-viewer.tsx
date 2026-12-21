import { useState, useEffect, useRef } from "preact/hooks";

const MAX_LINES = 200;
// Colour and cursor codes (CSI sequences) apps print for terminals.
// eslint-disable-next-line no-control-regex
const ANSI = /\x1b\[[0-?]*[ -/]*[@-~]/g;

interface Props {
  appId: string;
}

export function LogViewer({ appId }: Props) {
  const [lines, setLines] = useState<string[]>([]);
  const [connected, setConnected] = useState(false);
  const containerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let ws: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let stopped = false;

    const connect = () => {
      if (stopped) return;
      const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
      const url = `${proto}//${window.location.host}/api/apps/${appId}/logs`;
      ws = new WebSocket(url);

      ws.onopen = () => setConnected(true);
      ws.onclose = () => {
        setConnected(false);
        if (!stopped) reconnectTimer = setTimeout(connect, 3000);
      };
      ws.onerror = () => setConnected(false);

      ws.onmessage = (event) => {
        const msg = (event.data as string).replace(ANSI, "");
        setLines((prev) => {
          // Don't repeat the same message consecutively
          if (prev.length > 0 && prev[prev.length - 1] === msg) return prev;
          const next = [...prev, msg];
          return next.length > MAX_LINES ? next.slice(-MAX_LINES) : next;
        });
      };
    };

    connect();

    return () => {
      stopped = true;
      if (reconnectTimer) clearTimeout(reconnectTimer);
      ws?.close();
    };
  }, [appId]);

  useEffect(() => {
    const el = containerRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [lines]);

  return (
    <div class="bg-gray-950 rounded-lg border border-gray-800 overflow-hidden">
      <div class="flex items-center justify-between px-3 py-2 border-b border-gray-800">
        <span class="text-xs text-gray-500 font-mono">Logs</span>
        <span
          class={`text-xs ${connected ? "text-green-400" : "text-gray-500"}`}
        >
          {connected ? "Connected" : "Disconnected"}
        </span>
      </div>
      <div ref={containerRef} class="h-64 overflow-y-auto p-3 font-mono text-xs text-green-400 leading-relaxed">
        {lines.length === 0 && (
          <span class="text-gray-600">Waiting for logs...</span>
        )}
        {lines.map((line, i) => (
          <div key={i}>{line}</div>
        ))}
      </div>
    </div>
  );
}
