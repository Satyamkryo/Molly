import { useCallback, useEffect, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import Viewer from "./viewer/Viewer";
import ModelsSettings from "./settings/ModelsSettings";
import { streamChat } from "./agents/chat";

interface Workspace {
  id: string;
  title: string;
  createdAtMs: number;
  updatedAtMs: number;
}

interface AssetTraits {
  triangleCount: number;
  vertexCount: number;
  hasTexture: boolean;
  hasUv: boolean;
  hasRigOrSkin: boolean;
  hasNamedParts: boolean;
  namedParts: string[];
  boundsMin: [number, number, number];
  boundsMax: [number, number, number];
}

interface AssetVersion {
  id: string;
  assetId: string;
  workspaceId: string;
  versionNumber: number;
  parentVersionId: string | null;
  blobHash: string;
  kind: string;
  mime: string;
  toolId: string;
  jobId: string | null;
  paramsJson: string;
  traits: AssetTraits;
  byteLen: number;
  createdAtMs: number;
  path: string;
}

interface AssetBundle {
  asset: { id: string; workspaceId: string; name: string; createdAtMs: number };
  versions: AssetVersion[];
}

interface GenerateOutcome {
  job: { id: string; status: string };
  asset: AssetBundle["asset"];
  version: AssetVersion;
}

interface ExportOutcome {
  record: { id: string; versionId: string; path: string; byteLen: number };
  fileName: string;
}

interface ProfileSummary {
  id: string;
  kind: string;
  modelId: string | null;
  adapter: string;
}

interface ChatLine {
  who: "user" | "assistant";
  text: string;
}

function traitSummary(traits: AssetTraits): string {
  const present: string[] = [];
  if (traits.hasTexture) present.push("textured");
  if (traits.hasUv) present.push("UV-ready");
  if (traits.hasRigOrSkin) present.push("rigged");
  if (traits.hasNamedParts) present.push("named parts");
  return present.length > 0 ? present.join(" · ") : "plain mesh";
}

export default function App() {
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [workspaceId, setWorkspaceId] = useState<string | null>(null);
  const [newWorkspaceTitle, setNewWorkspaceTitle] = useState("");
  const [bundles, setBundles] = useState<AssetBundle[]>([]);
  const [prompt, setPrompt] = useState("");
  const [modelName, setModelName] = useState("");
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("Loading your workspace…");
  const [glbUrl, setGlbUrl] = useState<string | null>(null);
  const [triangles, setTriangles] = useState<number | null>(null);
  const [fps, setFps] = useState<number | null>(null);
  const [view, setView] = useState<"chat" | "settings">("chat");
  const [profiles, setProfiles] = useState<ProfileSummary[]>([]);
  const [chatLines, setChatLines] = useState<ChatLine[]>([
    {
      who: "assistant",
      text: "I'm Molly. Tell me what you'd like to make, and we'll shape it together.",
    },
  ]);
  const [chatInput, setChatInput] = useState("");
  const [chatBusy, setChatBusy] = useState(false);

  const chatProfile = profiles.find((p) => p.kind === "chat" && p.modelId);
  const chatModelName = chatProfile?.modelId ?? null;
  const generationProfile = profiles.find((p) => p.kind === "generation");

  const loadProfiles = useCallback(async () => {
    try {
      const list = await invoke<ProfileSummary[]>("list_profiles");
      setProfiles(list);
    } catch {
      setProfiles([]);
    }
  }, []);

  useEffect(() => {
    void loadProfiles();
  }, [loadProfiles]);

  const refreshAssets = useCallback(async (id: string) => {
    const result = await invoke<AssetBundle[]>("list_assets", { workspaceId: id });
    setBundles(result);
    return result;
  }, []);

  const viewVersion = useCallback((version: AssetVersion) => {
    setGlbUrl(convertFileSrc(version.path));
    setStatus(
      `Version ${version.versionNumber} · ${version.traits.triangleCount.toLocaleString()} triangles · ${traitSummary(version.traits)}`,
    );
  }, []);

  // Load workspaces once; create a first one when there is none yet.
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        let list = await invoke<Workspace[]>("list_workspaces");
        if (cancelled) return;
        if (list.length === 0) {
          const created = await invoke<Workspace>("create_workspace", {
            title: "My first model",
          });
          list = [created];
        }
        if (cancelled) return;
        setWorkspaces(list);
        const first = list[0];
        setWorkspaceId(first.id);
        await refreshAssets(first.id);
        if (!cancelled) {
          setStatus(
            list.length === 1 && first.title === "My first model"
              ? "Tell me what you'd like to make."
              : "Your earlier models are below — pick one to view or export.",
          );
        }
      } catch {
        if (!cancelled) {
          setStatus("Open Molly in its app window to use your saved models here.");
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [refreshAssets]);

  const selectWorkspace = async (id: string) => {
    setWorkspaceId(id);
    setBusy(true);
    try {
      await refreshAssets(id);
      setStatus("Workspace loaded.");
    } catch (error) {
      setStatus(`Could not load that workspace: ${String(error)}`);
    } finally {
      setBusy(false);
    }
  };

  const createWorkspace = async () => {
    const title = newWorkspaceTitle.trim();
    if (!title || busy) return;
    setBusy(true);
    try {
      const created = await invoke<Workspace>("create_workspace", { title });
      setWorkspaces((prev) => [...prev, created]);
      setNewWorkspaceTitle("");
      await selectWorkspace(created.id);
      setStatus(`“${title}” is ready — tell me what you'd like to make there.`);
    } catch (error) {
      setStatus(`Could not create that workspace: ${String(error)}`);
    } finally {
      setBusy(false);
    }
  };

  const runGenerate = async () => {
    const text = prompt.trim();
    if (!text || !workspaceId || busy) return;
    setBusy(true);
    setStatus("Making your model…");
    try {
      const outcome = await invoke<GenerateOutcome>("run_generate", {
        workspaceId,
        prompt: text,
        name: modelName.trim() ? modelName.trim() : null,
        profileId: generationProfile?.id ?? null,
        imageBase64: null,
      });
      setPrompt("");
      await refreshAssets(workspaceId);
      viewVersion(outcome.version);
      setStatus(
        "Here's your model — drag to look around it. Export it whenever you're ready.",
      );
    } catch (error) {
      setStatus(`I couldn't make that model just now: ${String(error)}`);
    } finally {
      setBusy(false);
    }
  };

  const exportVersion = async (version: AssetVersion) => {
    if (busy) return;
    setBusy(true);
    setStatus("Exporting your model…");
    try {
      const outcome = await invoke<ExportOutcome>("export_asset_version", {
        versionId: version.id,
      });
      setStatus(`Saved as ${outcome.fileName} in your Downloads folder.`);
    } catch (error) {
      setStatus(`That export didn't work: ${String(error)}`);
    } finally {
      setBusy(false);
    }
  };

  const sendChat = async () => {
    const text = chatInput.trim();
    if (!text || chatBusy) return;
    setChatInput("");
    setChatBusy(true);
    setChatLines((prev) => [
      ...prev,
      { who: "user", text },
      { who: "assistant", text: "" },
    ]);
    try {
      await streamChat(text, (event) => {
        if (!event.token) return;
        setChatLines((prev) => {
          const next = [...prev];
          const last = next[next.length - 1];
          if (last && last.who === "assistant") {
            next[next.length - 1] = { ...last, text: last.text + event.token };
          }
          return next;
        });
      });
    } catch (error) {
      const message = String(error);
      setChatLines((prev) => {
        const next = [...prev];
        const last = next[next.length - 1];
        if (last && last.who === "assistant" && !last.text) {
          next[next.length - 1] = { ...last, text: message };
        } else if (last && last.who === "assistant") {
          next[next.length - 1] = {
            ...last,
            text: `${last.text}\n${message}`,
          };
        }
        return next;
      });
    } finally {
      setChatBusy(false);
    }
  };

  const handleTriangles = useCallback((n: number) => setTriangles(n), []);
  const handleFps = useCallback((n: number) => setFps(n), []);

  return (
    <div className="app">
      <section className="chat" aria-label="Your workspace">
        <h1>Molly</h1>
        <p className="subtitle">What would you like to make?</p>

        {view === "settings" ? (
          <ModelsSettings
            onBack={() => setView("chat")}
            onChanged={() => void loadProfiles()}
          />
        ) : (
          <>
            <div className="toggle-row">
              <button
                type="button"
                className="primary"
                aria-pressed={view === "chat"}
                onClick={() => setView("chat")}
              >
                Chat
              </button>
              <button
                type="button"
                aria-pressed={false}
                onClick={() => setView("settings")}
              >
                Settings → Models
              </button>
            </div>

            <div className="chat-panel">
              <div className="transcript" aria-label="Conversation">
                {chatLines.map((line, index) => (
                  <div key={index} className={`message ${line.who}`}>
                    <span className="who">{line.who === "assistant" ? "Molly" : "You"}</span>
                    {line.text}
                  </div>
                ))}
              </div>
              {chatModelName ? (
                <p className="subtitle">{chatModelName}</p>
              ) : (
                <button type="button" onClick={() => setView("settings")}>
                  Connect a model in Settings
                </button>
              )}
              <div className="composer">
                <textarea
                  value={chatInput}
                  onChange={(event) => setChatInput(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter" && !event.shiftKey) {
                      event.preventDefault();
                      void sendChat();
                    }
                  }}
                  placeholder="Tell Molly what you'd like to make…"
                  rows={2}
                  aria-label="Message Molly"
                />
                <button
                  type="button"
                  className="primary"
                  onClick={() => void sendChat()}
                  disabled={chatBusy || !chatInput.trim()}
                >
                  {chatBusy ? "Sending…" : "Send"}
                </button>
              </div>
            </div>

        <div className="field">
          <label htmlFor="workspace-select">Workspace</label>
          <div className="row">
            <select
              id="workspace-select"
              value={workspaceId ?? ""}
              onChange={(event) => void selectWorkspace(event.target.value)}
              disabled={busy || workspaces.length === 0}
            >
              {workspaces.map((workspace) => (
                <option key={workspace.id} value={workspace.id}>
                  {workspace.title}
                </option>
              ))}
            </select>
          </div>
          <div className="row">
            <input
              value={newWorkspaceTitle}
              onChange={(event) => setNewWorkspaceTitle(event.target.value)}
              placeholder="New workspace name"
              aria-label="New workspace name"
            />
            <button
              type="button"
              onClick={() => void createWorkspace()}
              disabled={busy || !newWorkspaceTitle.trim()}
            >
              New workspace
            </button>
          </div>
        </div>

        <div className="field">
          <label htmlFor="prompt">Describe your model</label>
          <textarea
            id="prompt"
            value={prompt}
            onChange={(event) => setPrompt(event.target.value)}
            placeholder="A sturdy wooden chest with a curved lid"
            rows={3}
            aria-label="Describe your model"
          />
          <input
            value={modelName}
            onChange={(event) => setModelName(event.target.value)}
            placeholder="Name (optional)"
            aria-label="Model name (optional)"
          />
          <button
            type="button"
            className="primary"
            onClick={() => void runGenerate()}
            disabled={busy || !workspaceId || !prompt.trim()}
          >
            {busy ? "Working…" : "Make it"}
          </button>
        </div>

        <div className="assets" aria-label="Your models">
          {bundles.length === 0 ? (
            <p className="subtitle">Nothing made here yet. Your models will appear below.</p>
          ) : null}
          {bundles.map((bundle) => (
            <div key={bundle.asset.id} className="asset-group">
              <div className="asset-name">{bundle.asset.name}</div>
              {bundle.versions.map((version) => (
                <div key={version.id} className="version-row">
                  <div className="version-meta">
                    <span className="version-label">Version {version.versionNumber}</span>
                    <span className="subtitle">
                      {version.traits.triangleCount.toLocaleString()} triangles ·{" "}
                      {traitSummary(version.traits)} · {(version.byteLen / 1024).toFixed(1)} KB
                    </span>
                  </div>
                  <div className="version-actions">
                    <button type="button" onClick={() => viewVersion(version)}>
                      View
                    </button>
                    <button
                      type="button"
                      className="primary"
                      disabled={busy}
                      onClick={() => void exportVersion(version)}
                    >
                      Export
                    </button>
                  </div>
                </div>
              ))}
            </div>
          ))}
        </div>

        <p className="statusline" role="status">
          {status}
        </p>
          </>
        )}
      </section>

      <section className="stage" aria-label="3D viewer">
        <div className="viewer-wrap">
          <Viewer url={glbUrl} onTriangles={handleTriangles} onFps={handleFps} />
          <div className="hud">
            <div>
              {triangles !== null
                ? `${triangles.toLocaleString()} triangles`
                : "0 triangles"}
            </div>
            <div>{fps !== null ? `${fps} fps` : "-- fps"}</div>
          </div>
          {!glbUrl ? (
            <div className="notice">
              Your finished model will appear here. Drag to look around it from every side.
            </div>
          ) : null}
        </div>
      </section>
    </div>
  );
}
