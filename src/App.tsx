import { useCallback, useEffect, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import Viewer from "./viewer/Viewer";
import { streamChat, type ChatStreamResult } from "./agents/chat";

interface Message {
  role: "user" | "assistant";
  text: string;
}

interface GlbInfo {
  triangles: number;
  vertices: number;
  min: [number, number, number];
  max: [number, number, number];
}

interface RenderResult {
  pngBase64: string;
  elapsedMs: number;
  peakWorkingSetMb: number;
  triangles: number;
  width: number;
  height: number;
}

const AUTO_PROMPT = "Hello Molly, what can you help me make?";
const AUTO_LOAD_DELAY_MS = 6000;

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Fire-and-forget measurement line to the Rust core (stdout in debug builds). */
function spikeMeasure(label: string, value: number, triangles?: number): void {
  void invoke("spike_measure", { label, value, triangles: triangles ?? null }).catch(
    () => undefined,
  );
}

export default function App() {
  const [messages, setMessages] = useState<Message[]>([
    {
      role: "assistant",
      text: "Hi, I'm Molly. Tell me what you'd like to make, and we'll shape it together.",
    },
  ]);
  const [draft, setDraft] = useState("");
  const [streaming, setStreaming] = useState(false);
  const [firstTokenMs, setFirstTokenMs] = useState<number | null>(null);

  const [glbPath, setGlbPath] = useState<string | null>(null);
  const [glbUrl, setGlbUrl] = useState<string | null>(null);
  const [triangles, setTriangles] = useState<number | null>(null);
  const [rustTriangles, setRustTriangles] = useState<number | null>(null);
  const [fps, setFps] = useState<number | null>(null);
  const [status, setStatus] = useState("No model loaded yet.");

  const [rendering, setRendering] = useState(false);
  const [renderPng, setRenderPng] = useState<string | null>(null);
  const [renderMeta, setRenderMeta] = useState<RenderResult | null>(null);

  const autoRan = useRef(false);
  const fpsRef = useRef<number | null>(null);
  const trianglesRef = useRef<number | null>(null);
  fpsRef.current = fps;
  trianglesRef.current = triangles;

  const appendToken = useCallback((token: string) => {
    setMessages((prev) => {
      const next = [...prev];
      const last = next[next.length - 1];
      if (last && last.role === "assistant") {
        next[next.length - 1] = { ...last, text: last.text + token };
      } else {
        next.push({ role: "assistant", text: token });
      }
      return next;
    });
  }, []);

  const sendChat = useCallback(
    async (prompt: string) => {
      const text = prompt.trim();
      if (!text || streaming) return;
      setStreaming(true);
      setFirstTokenMs(null);
      setMessages((prev) => [
        ...prev,
        { role: "user", text },
        { role: "assistant", text: "" },
      ]);
      try {
        const result: ChatStreamResult = await streamChat(text, (event) => {
          if (event.token) appendToken(event.token);
          if (event.firstTokenMs !== null) setFirstTokenMs(event.firstTokenMs);
        });
        setFirstTokenMs(result.firstTokenMs);
        spikeMeasure("chat_first_token_ms", result.firstTokenMs);
        spikeMeasure("chat_total_ms", result.totalMs);
        return result;
      } catch (error) {
        appendToken(`\nSomething went wrong sending that: ${String(error)}`);
        return null;
      } finally {
        setStreaming(false);
      }
    },
    [appendToken, streaming],
  );

  const loadGlbPath = useCallback(async (path: string) => {
    setStatus(`Loading ${path} ...`);
    try {
      const info = await invoke<GlbInfo>("inspect_glb", { path });
      setRustTriangles(info.triangles);
      setGlbPath(path);
      setGlbUrl(`${convertFileSrc(path)}`);
      setStatus(
        `Loaded. Rust inspector: ${info.triangles.toLocaleString()} triangles, ` +
          `${info.vertices.toLocaleString()} vertices.`,
      );
      spikeMeasure("glb_loaded_triangles_rust", info.triangles, info.triangles);
      return path;
    } catch (error) {
      setStatus(`Could not load that file: ${String(error)}`);
      spikeMeasure("glb_load_error", 1);
      return null;
    }
  }, []);

  const loadTestGlb = useCallback(async () => {
    try {
      const path = await invoke<string>("test_glb_path");
      return loadGlbPath(path);
    } catch (error) {
      setStatus(
        `Generated test GLB not found. Run scripts/generate_test_glb.py first. (${String(error)})`,
      );
      return null;
    }
  }, [loadGlbPath]);

  const runOffscreen = useCallback(
    async (path: string | null) => {
      const target = path ?? glbPath;
      if (!target || rendering) return null;
      setRendering(true);
      setStatus("Rendering offscreen in the Rust core ...");
      try {
        const result = await invoke<RenderResult>("render_offscreen", { path: target });
        setRenderPng(`data:image/png;base64,${result.pngBase64}`);
        setRenderMeta(result);
        setStatus(
          `Offscreen render done: ${result.width}x${result.height} PNG in ` +
            `${result.elapsedMs} ms, peak working set ${result.peakWorkingSetMb.toFixed(1)} MB.`,
        );
        spikeMeasure("offscreen_render_ms", result.elapsedMs, result.triangles);
        spikeMeasure("offscreen_peak_working_set_mb_x10", Math.round(result.peakWorkingSetMb * 10));
        return result;
      } catch (error) {
        setStatus(`Offscreen render failed: ${String(error)}`);
        spikeMeasure("offscreen_render_error", 1);
        return null;
      } finally {
        setRendering(false);
      }
    },
    [glbPath, rendering],
  );

  const pickGlb = useCallback(async () => {
    const selected = await openDialog({
      multiple: false,
      filters: [{ name: "GLB model", extensions: ["glb"] }],
    });
    if (typeof selected === "string") {
      await loadGlbPath(selected);
    }
  }, [loadGlbPath]);

  const handleTriangles = useCallback((n: number) => {
    setTriangles(n);
    trianglesRef.current = n;
  }, []);

  const handleFps = useCallback((n: number) => {
    setFps(n);
    fpsRef.current = n;
  }, []);

  // Report FPS to the Rust core every 2 seconds so debug-build stdout
  // carries a machine-readable measurement trail (see milestone-0 report).
  useEffect(() => {
    const id = window.setInterval(() => {
      if (fpsRef.current !== null) {
        spikeMeasure("viewer_fps", fpsRef.current, trianglesRef.current ?? undefined);
      }
    }, 2000);
    return () => window.clearInterval(id);
  }, []);

  // Milestone 0 spike: run the whole proof sequence once on startup —
  // load the big GLB, stream one chat reply, render offscreen — after a
  // short idle window so idle memory can be sampled first.
  useEffect(() => {
    if (autoRan.current) return;
    autoRan.current = true;
    let cancelled = false;
    void (async () => {
      await sleep(AUTO_LOAD_DELAY_MS);
      if (cancelled) return;
      const path = await loadTestGlb();
      if (cancelled || !path) return;
      await sleep(1200);
      if (cancelled) return;
      await sendChat(AUTO_PROMPT);
      if (cancelled) return;
      await sleep(600);
      if (cancelled) return;
      await runOffscreen(path);
    })();
    return () => {
      cancelled = true;
    };
    // Run once on mount by design.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const onSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    const text = draft;
    setDraft("");
    void sendChat(text);
  };

  return (
    <div className="app">
      <section className="chat" aria-label="Chat with Molly">
        <h1>Molly</h1>
        <p className="subtitle">
          Milestone 0 spike: streamed reply, big-model viewer, offscreen render.
        </p>
        <div className="transcript" aria-live="polite">
          {messages.map((message, index) => (
            <div key={index} className={`message ${message.role}`}>
              <span className="who">{message.role === "user" ? "You" : "Molly"}</span>
              {message.text}
            </div>
          ))}
        </div>
        {firstTokenMs !== null ? (
          <p className="subtitle">First streamed token: {firstTokenMs} ms</p>
        ) : null}
        <form className="composer" onSubmit={onSubmit}>
          <textarea
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault();
                const text = draft;
                setDraft("");
                void sendChat(text);
              }
            }}
            placeholder="What would you like to make?"
            rows={2}
            aria-label="Message Molly"
          />
          <button type="submit" className="primary" disabled={streaming || !draft.trim()}>
            {streaming ? "Sending..." : "Send"}
          </button>
        </form>
      </section>

      <section className="stage" aria-label="3D viewer">
        <div className="toolbar">
          <button type="button" className="primary" onClick={() => void loadTestGlb()}>
            Load generated 1M+ triangle GLB
          </button>
          <button type="button" onClick={() => void pickGlb()}>
            Open a GLB from disk...
          </button>
          <button
            type="button"
            onClick={() => void runOffscreen(null)}
            disabled={!glbPath || rendering}
          >
            {rendering ? "Rendering..." : "Offscreen render (Rust)"}
          </button>
          <button
            type="button"
            onClick={() => {
              setGlbPath(null);
              setGlbUrl(null);
              setTriangles(null);
              setRustTriangles(null);
              setStatus("No model loaded yet.");
            }}
            disabled={!glbPath}
          >
            Clear model
          </button>
        </div>

        <div className="viewer-wrap">
          <Viewer url={glbUrl} onTriangles={handleTriangles} onFps={handleFps} />
          <div className="hud">
            <div>
              {triangles !== null
                ? `${triangles.toLocaleString()} triangles (viewer)`
                : "0 triangles"}
              {rustTriangles !== null ? (
                <span className="muted"> / {rustTriangles.toLocaleString()} (core)</span>
              ) : null}
            </div>
            <div>{fps !== null ? `${fps} fps` : "-- fps"}</div>
          </div>
          {!glbUrl ? (
            <div className="notice">
              No model loaded. Use a button above to load the generated test model or
              any GLB from disk, then drag to orbit.
            </div>
          ) : null}
        </div>

        <p className="statusline" role="status">
          {status}
        </p>

        {renderPng && renderMeta ? (
          <div className="render-result">
            <img src={renderPng} alt="Offscreen render from the Rust core" />
            <div className="meta">
              <div>
                <strong>Offscreen render (Rust core)</strong>
              </div>
              <div>
                {renderMeta.width}x{renderMeta.height} PNG, {renderMeta.triangles.toLocaleString()}{" "}
                triangles
              </div>
              <div>Render time: {renderMeta.elapsedMs} ms</div>
              <div>Peak working set: {renderMeta.peakWorkingSetMb.toFixed(1)} MB</div>
            </div>
          </div>
        ) : null}
      </section>
    </div>
  );
}
