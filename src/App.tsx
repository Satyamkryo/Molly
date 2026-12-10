import { useCallback, useEffect, useReducer, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import Viewer from "./viewer/Viewer";
import ModelsSettings from "./settings/ModelsSettings";
import {
  approveImage as approveImageCmd,
  commentOnImage,
  confirmGeneration,
  getBrief,
  getImageData,
  getTokenBudget,
  listImageCards,
  listMessages,
  sendMessage,
  setTokenBudget,
  startReferenceImage,
  stopReply as stopReplyCmd,
  updateBrief,
} from "./agents/chat";
import BriefCard from "./chat/BriefCard";
import ImageModal from "./chat/ImageModal";
import {
  chatReducer,
  initialChatState,
  type Brief,
  type ChatItem,
  type DeliveryEvent,
  type Region,
} from "./chat/reducer";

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
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("Loading your workspace…");
  const [glbUrl, setGlbUrl] = useState<string | null>(null);
  const [triangles, setTriangles] = useState<number | null>(null);
  const [fps, setFps] = useState<number | null>(null);
  const [view, setView] = useState<"chat" | "settings">("chat");
  const [profiles, setProfiles] = useState<ProfileSummary[]>([]);
  // Chat state lives in the pure reducer: job events update items
  // only, so the draft, caret and focus survive any background job.
  const [chatState, dispatch] = useReducer(chatReducer, initialChatState);
  const [selectedCardId, setSelectedCardId] = useState<string | null>(null);
  const [budgetInput, setBudgetInput] = useState("");
  const bundlesRef = useRef<AssetBundle[]>([]);
  const approvedRef = useRef<string | null>(null);
  approvedRef.current = chatState.approvedImageVersionId;
  useEffect(() => {
    bundlesRef.current = bundles;
  }, [bundles]);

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

  useEffect(() => {
    void getTokenBudget()
      .then((budget) => {
        if (budget !== null) setBudgetInput(String(budget));
      })
      .catch(() => {});
  }, []);

  // Released delivery events from the core. The core decides when
  // each may be shown; this only applies them (in order) and loads
  // image bytes for a moved card.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void listen<DeliveryEvent>("molly-delivery", (event) => {
      const delivery = event.payload;
      dispatch({ type: "delivery", event: delivery });
      const kind = delivery.kind;
      if (kind.kind === "cardMoved" && delivery.cardId && kind.versionId) {
        const cardId = delivery.cardId;
        const versionId = kind.versionId;
        void getImageData(versionId)
          .then((url) =>
            dispatch({
              type: "image_data_loaded",
              cardId,
              versionId,
              imageDataUrl: url,
              approved: approvedRef.current === versionId,
            }),
          )
          .catch(() => {});
      }
      if (kind.kind === "completed" && kind.versionId) {
        for (const bundle of bundlesRef.current) {
          const version = bundle.versions.find((v) => v.id === kind.versionId);
          if (version) {
            viewVersionRef.current(version);
            break;
          }
        }
      }
    })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  const loadConversation = useCallback(async (id: string) => {
    dispatch({ type: "reset" });
    try {
      const messages = await listMessages(id);
      if (messages.length > 0) {
        dispatch({ type: "history_loaded", messages });
      } else {
        dispatch({
          type: "token",
          text: "I'm Molly. Tell me what you'd like to make, and we'll shape it together.",
        });
      }
      const brief = await getBrief(id);
      if (brief) dispatch({ type: "brief_proposed", brief });
      const cards = await listImageCards(id);
      if (cards.length > 0) {
        dispatch({
          type: "cards_loaded",
          cards: cards.map((c) => ({
            cardId: c.id,
            versionId: c.versionId,
            state: (c.state === "ready" || c.state === "failed" ? c.state : "creating") as
              | "creating"
              | "ready"
              | "failed",
            stage: c.stage,
            percent: c.progressPercent,
          })),
        });
        for (const card of cards) {
          if (card.versionId) {
            const versionId = card.versionId;
            void getImageData(versionId)
              .then((url) =>
                dispatch({
                  type: "image_data_loaded",
                  cardId: card.id,
                  versionId,
                  imageDataUrl: url,
                  approved: false,
                }),
              )
              .catch(() => {});
          }
        }
      }
    } catch {
      // Browser-only preview: the greeting stays the token above.
    }
  }, []);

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

  const viewVersionRef = useRef(viewVersion);
  viewVersionRef.current = viewVersion;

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
        await loadConversation(first.id);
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
  }, [refreshAssets, loadConversation]);

  const selectWorkspace = async (id: string) => {
    setWorkspaceId(id);
    setBusy(true);
    try {
      await refreshAssets(id);
      await loadConversation(id);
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
    const text = chatState.draft.trim();
    if (!text || !workspaceId || chatState.replyStreaming) return;
    dispatch({
      type: "user_sent",
      id: `u-${Date.now()}-${Math.floor(Math.random() * 1e6)}`,
      text,
    });
    try {
      const dto = await sendMessage(workspaceId, text, (token) => {
        dispatch({ type: "token", text: token });
      });
      if (dto.brief) {
        dispatch({ type: "brief_proposed", brief: dto.brief });
      } else if (dto.briefRejected && chatState.brief) {
        dispatch({
          type: "notice_added",
          id: `brief-${Date.now()}`,
          text: "I kept your earlier brief — the new one didn't come through clearly. Tell me again what you'd like, and I'll refresh it.",
        });
      }
    } catch (error) {
      const message = String(error);
      dispatch({
        type: "notice_added",
        id: `err-${Date.now()}`,
        text: message,
        settingsAction: message.includes("Connect a model"),
      });
    } finally {
      dispatch({ type: "reply_ended" });
    }
  };

  const saveBriefForm = async (brief: Brief) => {
    if (!workspaceId) return;
    try {
      const saved = await updateBrief(workspaceId, brief);
      dispatch({ type: "brief_proposed", brief: saved });
    } catch (error) {
      dispatch({
        type: "notice_added",
        id: `brief-err-${Date.now()}`,
        text: String(error),
      });
    }
  };

  const confirmMake = async (brief: Brief) => {
    if (!workspaceId || busy) return;
    await saveBriefForm(brief);
    try {
      const result = await confirmGeneration(
        workspaceId,
        generationProfile?.id ?? null,
        chatState.approvedImageVersionId,
      );
      if (result.outcome !== "started") {
        dispatch({
          type: "notice_added",
          id: `confirm-${Date.now()}`,
          text:
            result.message ??
            "Molly can't start that just yet. Your brief is saved — check the connection in Settings → Models.",
          settingsAction: result.outcome === "missingService",
        });
      }
    } catch (error) {
      dispatch({
        type: "notice_added",
        id: `confirm-err-${Date.now()}`,
        text: String(error),
        settingsAction: true,
      });
    }
  };

  const createReference = async (brief: Brief) => {
    if (!workspaceId) return;
    await saveBriefForm(brief);
    try {
      const card = await startReferenceImage(workspaceId);
      dispatch({
        type: "delivery",
        event: {
          conversationId: workspaceId,
          cardId: card.id,
          kind: { kind: "cardStarted", stage: card.stage },
        },
      });
    } catch (error) {
      dispatch({
        type: "notice_added",
        id: `img-err-${Date.now()}`,
        text: String(error),
        settingsAction: true,
      });
    }
  };

  const sendImageComment = async (cardId: string, versionId: string, region: Region, comment: string) => {
    if (!workspaceId) return;
    try {
      await commentOnImage(workspaceId, cardId, versionId, region, comment);
      dispatch({
        type: "delivery",
        event: {
          conversationId: workspaceId,
          cardId,
          kind: { kind: "cardStarted", stage: "Creating revised reference picture" },
        },
      });
    } catch (error) {
      dispatch({
        type: "notice_added",
        id: `img-err-${Date.now()}`,
        text: String(error),
        settingsAction: true,
      });
    }
  };

  const approvePicture = async (versionId: string) => {
    if (!workspaceId) return;
    try {
      await approveImageCmd(workspaceId, versionId);
      dispatch({ type: "image_approved", versionId });
    } catch (error) {
      dispatch({
        type: "notice_added",
        id: `approve-err-${Date.now()}`,
        text: String(error),
      });
    }
  };

  const cancelJob = async (jobId: string) => {
    try {
      await invoke("cancel_job", { jobId });
    } catch (error) {
      setStatus(`That job couldn't be cancelled just now: ${String(error)}`);
    }
  };

  const saveBudget = async () => {
    const value = Number.parseInt(budgetInput.trim(), 10);
    try {
      await setTokenBudget(Number.isNaN(value) ? 0 : value);
      setStatus("Token budget saved.");
    } catch (error) {
      setStatus(`That budget couldn't be saved: ${String(error)}`);
    }
  };

  const renderItem = (item: ChatItem) => {
    switch (item.type) {
      case "user":
        return (
          <div key={item.id} className="message user">
            <span className="who">You</span>
            {item.text}
          </div>
        );
      case "assistant":
        return (
          <div key={item.id} className="message assistant">
            <span className="who">Molly</span>
            {item.text}
          </div>
        );
      case "brief":
        return (
          <BriefCard
            key={`brief-${JSON.stringify(item.brief)}`}
            brief={item.brief}
            onSave={(brief) => void saveBriefForm(brief)}
            onConfirm={(brief) => void confirmMake(brief)}
            onReference={(brief) => void createReference(brief)}
          />
        );
      case "imageCard": {
        const { card } = item;
        return (
          <button
            key={card.cardId}
            type="button"
            className="image-card"
            onClick={() => setSelectedCardId(card.cardId)}
            aria-label={
              card.state === "ready"
                ? "Open the reference picture larger"
                : "Reference picture in progress"
            }
          >
            {card.state === "ready" && card.imageDataUrl ? (
              <img src={card.imageDataUrl} alt="Reference picture of your model" />
            ) : (
              <span className="silhouette" aria-hidden="true">
                {card.percent !== null ? `${card.percent}%` : ""}
              </span>
            )}
            <span className="image-card-label">
              {card.state === "failed"
                ? card.error ?? "That picture could not be made"
                : card.stage}
              {card.state === "creating" && card.percent !== null
                ? ` · ${card.percent}%`
                : ""}
              {card.approvedVersionId !== null &&
              card.approvedVersionId === card.versionId
                ? " · approved"
                : ""}
              {card.versions.length > 1 ? ` · ${card.versions.length} versions` : ""}
            </span>
          </button>
        );
      }
      case "job":
        return (
          <div key={item.id} className="job-card" aria-label="Background generation">
            <span className={`job-dot${item.done ? "" : " job-dot-running"}`} aria-hidden="true" />
            <span className="job-text">
              {item.error
                ? item.error
                : item.done
                  ? (item.message ?? "Your model is ready")
                  : "3D generation running in background"}
              {!item.done && item.percent !== null ? ` · ${item.percent}%` : ""}
              {!item.done ? ` · ${item.stage}` : ""}
            </span>
            {!item.done ? (
              <button type="button" onClick={() => void cancelJob(item.jobId)}>
                Cancel job
              </button>
            ) : item.versionId && !item.error ? (
              <button
                type="button"
                onClick={() => {
                  for (const bundle of bundles) {
                    const version = bundle.versions.find((v) => v.id === item.versionId);
                    if (version) {
                      viewVersion(version);
                      break;
                    }
                  }
                  void refreshAssets(workspaceId ?? "").catch(() => {});
                }}
              >
                View model
              </button>
            ) : null}
          </div>
        );
      case "notice":
        return (
          <div key={item.id} className="message assistant notice-message">
            {item.text}
            {item.settingsAction ? (
              <span className="notice-action">
                <button type="button" onClick={() => setView("settings")}>
                  Open Settings → Models
                </button>
              </span>
            ) : null}
          </div>
        );
      default:
        return null;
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
                {chatState.items.map(renderItem)}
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
                  value={chatState.draft}
                  onChange={(event) =>
                    dispatch({ type: "draft_changed", text: event.target.value })
                  }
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
                {chatState.replyStreaming ? (
                  <button
                    type="button"
                    onClick={() => {
                      if (workspaceId) void stopReplyCmd(workspaceId).catch(() => {});
                    }}
                  >
                    Stop reply
                  </button>
                ) : (
                  <button
                    type="button"
                    className="primary"
                    onClick={() => void sendChat()}
                    disabled={!chatState.draft.trim()}
                  >
                    Send
                  </button>
                )}
              </div>
              <div className="budget-row">
                <label htmlFor="token-budget">Token budget for this conversation (0 = no limit)</label>
                <input
                  id="token-budget"
                  value={budgetInput}
                  onChange={(event) => setBudgetInput(event.target.value)}
                  inputMode="numeric"
                  placeholder="No limit"
                  aria-label="Token budget for this conversation"
                />
                <button type="button" onClick={() => void saveBudget()}>
                  Save budget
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

      {selectedCardId &&
      (() => {
        const found = chatState.items.find(
          (item) => item.type === "imageCard" && item.card.cardId === selectedCardId,
        );
        if (!found || found.type !== "imageCard") return null;
        const card = found.card;
        return (
          <ImageModal
            card={card}
            onClose={() => setSelectedCardId(null)}
            onComment={(region, comment) => {
              if (card.versionId) {
                void sendImageComment(card.cardId, card.versionId, region, comment);
              }
            }}
            onApprove={(versionId) => void approvePicture(versionId)}
            onFetchData={(versionId) => getImageData(versionId)}
          />
        );
      })()}
    </div>
  );
}
