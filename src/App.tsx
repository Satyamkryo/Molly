import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";
import { convertFileSrc, invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import ModelsSettings from "./settings/ModelsSettings";
import Appearance from "./settings/Appearance";
import Podium from "./podium/Podium";
import Sidebar, { type SidebarScreen } from "./ui/Sidebar";
import Composer, { ComposerContextRow, type ModelMenuGroup } from "./ui/Composer";
import Gallery, {
  buildGalleryItems,
  type GalleryAssetItem,
  type GalleryImageItem,
  type GalleryItem,
} from "./ui/Gallery";
import Conversation from "./chat/Conversation";
import ImageModal from "./chat/ImageModal";
import { PanelIcon, CubeIcon } from "./ui/icons";
import {
  initialPodiumState,
  podiumActionForDelivery,
  podiumFpsCap,
  podiumReducer,
  podiumShouldRender,
} from "./podium/state";
import {
  traitSummary,
  type AssetBundleView as AssetBundle,
  type AssetVersionView as AssetVersion,
  type ExportOutcomeView,
} from "./podium/types";
import {
  approveImage as approveImageCmd,
  commentOnImage,
  confirmGeneration,
  getBrief,
  getImageData,
  importReferenceImage,
  listImageCardVersions,
  listImageCards,
  listJobs,
  listMessages,
  sendMessage,
  startReferenceImage,
  stopReply as stopReplyCmd,
  updateBrief,
} from "./agents/chat";
import {
  chatReducer,
  initialChatState,
  type Brief,
  type DeliveryEvent,
  type Region,
} from "./chat/reducer";
import { applyTheme, loadTheme, themeIds, type ThemeId } from "./design-system/tokens";
import { screenSeed, type SeedScreen } from "./dev/screenSeed";

interface Workspace {
  id: string;
  title: string;
  createdAtMs: number;
  updatedAtMs: number;
}

interface ExportOutcome {
  record: { id: string; versionId: string; path: string; byteLen: number };
  fileName: string;
}

interface ProfileSummary {
  id: string;
  label: string;
  kind: string;
  baseUrl: string;
  modelId: string | null;
  adapter: string;
  hasKey: boolean;
}

interface GalleryView {
  assets: AssetBundle[];
  imageCards: {
    id: string;
    workspaceId: string;
    versionId: string | null;
    state: string;
    createdAtMs: number;
  }[];
}

type Screen = "chat" | "gallery" | "settings";
type SettingsTab = "models" | "appearance";

const EXAMPLE_CHIPS = [
  "A worn treasure chest for my mobile game",
  "A little robot for my homepage",
] as const;

function seedToScreen(seed: SeedScreen | null): { screen: Screen; tab: SettingsTab } {
  if (seed === "gallery") return { screen: "gallery", tab: "models" };
  if (seed === "models") return { screen: "settings", tab: "models" };
  if (seed === "appearance") return { screen: "settings", tab: "appearance" };
  return { screen: "chat", tab: "models" };
}

export default function App() {
  const seed = useMemo(() => screenSeed(), []);
  const seedVp = useMemo(() => seedToScreen(seed), [seed]);
  const [screen, setScreen] = useState<Screen>(seedVp.screen);
  const [settingsTab, setSettingsTab] = useState<SettingsTab>(seedVp.tab);
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [workspaceId, setWorkspaceId] = useState<string | null>(null);
  const [bundles, setBundles] = useState<AssetBundle[]>([]);
  const [profiles, setProfiles] = useState<ProfileSummary[]>([]);
  const [catalogs, setCatalogs] = useState<Record<string, { modelId: string; visionCapable: boolean }[]>>({});
  const [selectedChat, setSelectedChat] = useState<{ profileId: string; modelId: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [announce, setAnnounce] = useState("");
  const [triangles, setTriangles] = useState<number | null>(null);
  const [fps, setFps] = useState<number | null>(null);
  const [showHud] = useState(
    () =>
      import.meta.env.DEV &&
      typeof window !== "undefined" &&
      new URLSearchParams(window.location.search).has("measure"),
  );
  const [chatState, dispatch] = useReducer(chatReducer, initialChatState);
  const [podiumState, dispatchPodium] = useReducer(podiumReducer, initialPodiumState);
  const [podiumFull, setPodiumFull] = useState(false);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [exportOutcome, setExportOutcome] = useState<ExportOutcomeView | null>(null);
  const [selectedCardId, setSelectedCardId] = useState<string | null>(null);
  const [pendingCardVersionId, setPendingCardVersionId] = useState<string | null>(null);
  const [briefConfirmed, setBriefConfirmed] = useState(false);
  const [theme, setTheme] = useState<ThemeId>(() => loadTheme());
  const [galleryItems, setGalleryItems] = useState<GalleryItem[]>([]);
  const [galleryLoading, setGalleryLoading] = useState(false);
  const [composerFocusNonce, setComposerFocusNonce] = useState(0);
  const [galleryDraft, setGalleryDraft] = useState("");
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const workspaceIdRef = useRef<string | null>(null);
  workspaceIdRef.current = workspaceId;
  const bundlesRef = useRef<AssetBundle[]>([]);
  bundlesRef.current = bundles;
  const approvedRef = useRef<string | null>(null);
  approvedRef.current = chatState.approvedImageVersionId;
  const chatStateRef = useRef(chatState);
  chatStateRef.current = chatState;
  const seedAppliedRef = useRef(false);

  const chatProfiles = useMemo(() => profiles.filter((p) => p.kind === "chat"), [profiles]);
  const chatProfile = useMemo(() => {
    if (selectedChat) {
      const found = chatProfiles.find(
        (p) => p.id === selectedChat.profileId && p.modelId === selectedChat.modelId,
      );
      if (found) return found;
    }
    return chatProfiles.find((p) => p.modelId) ?? null;
  }, [chatProfiles, selectedChat]);
  const generation3dProfileId = useMemo(() => {
    const gen = profiles.filter((p) => p.kind === "generation");
    const roled = gen.find((p) => {
      try {
        const opts = JSON.parse(p_options(p)) as Record<string, unknown>;
        return opts.role === "model" || opts.role === "both";
      } catch {
        return false;
      }
    });
    return (roled ?? gen[0])?.id ?? null;
  }, [profiles]);
  function p_options(p: ProfileSummary): string {
    return (p as ProfileSummary & { optionsJson?: string }).optionsJson ?? "{}";
  }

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

  // Stored theme (config in the store) wins over the local cache;
  // the cache already applied a theme before first render.
  useEffect(() => {
    if (!isTauri()) return;
    void invoke<string | null>("get_theme")
      .then((stored) => {
        if (stored && (themeIds as readonly string[]).includes(stored)) {
          const id = stored as ThemeId;
          applyTheme(id);
          setTheme(id);
        }
      })
      .catch(() => {});
  }, []);

  const pickTheme = useCallback((id: ThemeId) => {
    applyTheme(id);
    setTheme(id);
    if (isTauri()) void invoke("set_theme", { theme: id }).catch(() => {});
  }, []);

  const applyDelivery = useCallback((delivery: DeliveryEvent) => {
    dispatch({ type: "delivery", event: delivery });
    const podiumAction = podiumActionForDelivery(delivery);
    if (podiumAction) dispatchPodium(podiumAction);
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
  }, []);

  const refreshAssetsRef = useRef<(id: string) => Promise<AssetBundle[]>>(async () => []);
  const refreshAssets = useCallback(async (id: string) => {
    const result = await invoke<AssetBundle[]>("list_assets", { workspaceId: id });
    setBundles(result);
    dispatchPodium({
      type: "assets_loaded",
      versions: result.flatMap((bundle) =>
        bundle.versions
          .filter((v) => v.kind === "glb")
          .map((v) => ({
            versionId: v.id,
            assetId: v.assetId,
            versionNumber: v.versionNumber,
            createdAtMs: v.createdAtMs,
          })),
      ),
    });
    return result;
  }, []);
  refreshAssetsRef.current = refreshAssets;

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    if (!isTauri()) return;
    void listen<DeliveryEvent>("molly-delivery", (event) => {
      const delivery = event.payload;
      applyDelivery(delivery);
      const kind = delivery.kind;
      if (kind.kind === "completed" && kind.versionId) {
        const ws = workspaceIdRef.current;
        if (ws) {
          void refreshAssetsRef
            .current(ws)
            .then((fresh) => {
              const version = fresh
                .flatMap((b) => b.versions)
                .find((v) => v.id === kind.versionId);
              if (version) {
                setAnnounce(
                  `Your model is ready — Version ${version.versionNumber}.`,
                );
              }
            })
            .catch(() => {});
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
  }, [applyDelivery]);

  const loadConversation = useCallback(
    async (id: string) => {
      dispatch({ type: "reset" });
      dispatchPodium({ type: "reset_running" });
      setBriefConfirmed(false);
      setSelectedCardId(null);
      try {
        const messages = await listMessages(id);
        if (messages.length > 0) dispatch({ type: "history_loaded", messages });
        const brief = await getBrief(id);
        if (brief) dispatch({ type: "brief_proposed", brief });
        const cards = await listImageCards(id);
        if (cards.length > 0) {
          const versionsByCard = await Promise.all(
            cards.map(async (c) => {
              try {
                return [c.id, await listImageCardVersions(c.id)] as const;
              } catch {
                return [c.id, [] as string[]] as const;
              }
            }),
          );
          const versionsMap = new Map(versionsByCard);
          dispatch({
            type: "cards_loaded",
            cards: cards.map((c) => ({
              cardId: c.id,
              versionId: c.versionId,
              state: c.state === "ready" || c.state === "failed" ? c.state : "creating",
              stage: c.stage,
              percent: c.progressPercent,
              versions: versionsMap.get(c.id) ?? [],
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
        // Still-running jobs from the store become job cards again.
        try {
          const jobs = await listJobs(id);
          for (const job of jobs) {
            if (job.toolId !== "generate") continue;
            if (!["pending", "running", "needs_recovery"].includes(job.status)) continue;
            applyDelivery({
              conversationId: id,
              jobId: job.id,
              kind: { kind: "jobStarted", stage: "3D generation running in background" },
            });
          }
        } catch {
          // Job reconstruction is best-effort on load.
        }
      } catch {
        // Browser-only preview: the opening screen stays empty.
      }
    },
    [applyDelivery],
  );

  // Pending gallery/modal open: once the conversation is loaded,
  // open the card that owns the requested image version.
  useEffect(() => {
    if (!pendingCardVersionId) return;
    const found = chatState.items.find(
      (item) => item.type === "imageCard" && item.card.versionId === pendingCardVersionId,
    );
    if (found && found.type === "imageCard") {
      setSelectedCardId(found.card.cardId);
      setPendingCardVersionId(null);
    }
  }, [pendingCardVersionId, chatState.items]);

  // First load: workspaces, first one created when there is none.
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
        if (!cancelled) setLoaded(true);
        // Dev screenshot seed: settle the podium/modal for the
        // requested screen after the real load above.
        if (!cancelled && seed && !seedAppliedRef.current) {
          seedAppliedRef.current = true;
          if (seed === "main" || seed === "conversation") {
            dispatchPodium({ type: "set_open", open: false });
          }
          if (seed === "image") {
            try {
              const cards = await listImageCards(first.id);
              const ready = cards.find((c) => c.state === "ready" && c.versionId);
              if (ready?.versionId) setPendingCardVersionId(ready.versionId);
            } catch {
              // The modal seed is best-effort for captures.
            }
          }
        }
      } catch {
        if (!cancelled) setLoaded(true);
      }
    })();
    return () => {
      cancelled = true;
    };
    // Load once on mount; seed only reads the loaded state after.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const selectedVersion = useMemo(
    () =>
      bundles
        .flatMap((bundle) => bundle.versions)
        .filter((v) => v.kind === "glb")
        .find((v) => v.id === podiumState.selectedVersionId) ?? null,
    [bundles, podiumState.selectedVersionId],
  );
  const glbUrl = selectedVersion ? convertFileSrcSafe(selectedVersion.path) : null;
  const generationRunning = podiumState.runningJobIds.length > 0;
  const currentWorkspace = workspaces.find((w) => w.id === workspaceId) ?? null;

  const viewVersion = useCallback((version: AssetVersion, open = true) => {
    dispatchPodium({
      type: "select_version",
      versionId: version.id,
      assetId: version.assetId,
      open,
    });
    setScreen("chat");
  }, []);

  const selectWorkspace = useCallback(
    async (id: string) => {
      setWorkspaceId(id);
      setPodiumFull(false);
      setExportOutcome(null);
      setScreen("chat");
      setBusy(true);
      try {
        await refreshAssets(id);
        await loadConversation(id);
      } catch (error) {
        setAnnounce(`Could not load that workspace: ${String(error)}`);
      } finally {
        setBusy(false);
      }
    },
    [refreshAssets, loadConversation],
  );

  const createWorkspace = useCallback(
    async (title: string): Promise<Workspace | null> => {
      try {
        const created = await invoke<Workspace>("create_workspace", { title });
        setWorkspaces((prev) => [...prev, created]);
        return created;
      } catch (error) {
        setAnnounce(`Could not create that workspace: ${String(error)}`);
        return null;
      }
    },
    [],
  );

  const newChat = useCallback(async () => {
    if (busy) return;
    const created = await createWorkspace("New chat");
    if (!created) return;
    await selectWorkspace(created.id);
    setComposerFocusNonce((n) => n + 1);
  }, [busy, createWorkspace, selectWorkspace]);

  const renameWorkspace = useCallback(
    async (id: string, title: string) => {
      try {
        const renamed = await invoke<Workspace>("rename_workspace", {
          workspaceId: id,
          title,
        });
        setWorkspaces((prev) => prev.map((w) => (w.id === id ? renamed : w)));
      } catch (error) {
        setAnnounce(`That chat name couldn't be saved: ${String(error)}`);
      }
    },
    [],
  );

  const sendText = useCallback(
    async (wsId: string, text: string) => {
      dispatch({
        type: "user_sent",
        id: `u-${Date.now()}-${Math.floor(Math.random() * 1e6)}`,
        text,
      });
      try {
        const dto = await sendMessage(wsId, text, (token) => {
          dispatch({ type: "token", text: token });
        });
        if (dto.brief) {
          dispatch({ type: "brief_proposed", brief: dto.brief });
          setBriefConfirmed(false);
        } else if (dto.briefRejected && chatStateRef.current.brief) {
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
    },
    [],
  );

  const sendChat = useCallback(async () => {
    const text = chatStateRef.current.draft.trim();
    const ws = workspaceIdRef.current;
    if (!text || !ws || chatStateRef.current.replyStreaming) return;
    await sendText(ws, text);
  }, [sendText]);

  const startNewChatWithText = useCallback(
    async (text: string) => {
      const trimmed = text.trim();
      if (!trimmed || busy) return;
      setBusy(true);
      try {
        const created = await createWorkspace(trimmed.slice(0, 60));
        if (!created) return;
        setGalleryDraft("");
        setWorkspaceId(created.id);
        setScreen("chat");
        await refreshAssets(created.id);
        await loadConversation(created.id);
        await sendText(created.id, trimmed);
      } finally {
        setBusy(false);
      }
    },
    [busy, createWorkspace, refreshAssets, loadConversation, sendText],
  );

  const exportVersion = useCallback(
    async (version: AssetVersion, exactOriginal = false) => {
      if (busy) return;
      setBusy(true);
      try {
        const outcome = await invoke<ExportOutcome>("export_asset_version", {
          versionId: version.id,
          exactOriginal,
        });
        setExportOutcome({ fileName: outcome.fileName, path: outcome.record.path });
        dispatchPodium({ type: "set_open", open: true });
      } catch (error) {
        setAnnounce(`That export didn't work: ${String(error)}`);
      } finally {
        setBusy(false);
      }
    },
    [busy],
  );

  const showExportInFolder = useCallback(async () => {
    if (!exportOutcome) return;
    try {
      await invoke("show_in_folder", { path: exportOutcome.path });
    } catch (error) {
      setAnnounce(`That folder couldn't be opened: ${String(error)}`);
    }
  }, [exportOutcome]);

  const saveBriefForm = useCallback(
    async (brief: Brief) => {
      const ws = workspaceIdRef.current;
      if (!ws) return;
      try {
        const saved = await updateBrief(ws, brief);
        dispatch({ type: "brief_proposed", brief: saved });
        setBriefConfirmed(false);
      } catch (error) {
        dispatch({
          type: "notice_added",
          id: `brief-err-${Date.now()}`,
          text: String(error),
        });
      }
    },
    [],
  );

  const confirmMake = useCallback(
    async (brief: Brief) => {
      const ws = workspaceIdRef.current;
      if (!ws || busy) return;
      await saveBriefForm(brief);
      try {
        const result = await confirmGeneration(
          ws,
          generation3dProfileId,
          chatStateRef.current.approvedImageVersionId,
        );
        if (result.outcome === "started") {
          setBriefConfirmed(true);
        } else {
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
    },
    [busy, generation3dProfileId, saveBriefForm],
  );

  const createReference = useCallback(
    async (brief: Brief) => {
      const ws = workspaceIdRef.current;
      if (!ws) return;
      await saveBriefForm(brief);
      try {
        const card = await startReferenceImage(ws);
        applyDelivery({
          conversationId: ws,
          cardId: card.id,
          kind: { kind: "cardStarted", stage: card.stage },
        });
      } catch (error) {
        dispatch({
          type: "notice_added",
          id: `img-err-${Date.now()}`,
          text: String(error),
          settingsAction: true,
        });
      }
    },
    [applyDelivery, saveBriefForm],
  );

  const sendImageComment = useCallback(
    async (cardId: string, versionId: string, region: Region, comment: string) => {
      const ws = workspaceIdRef.current;
      if (!ws) return;
      try {
        await commentOnImage(ws, cardId, versionId, region, comment);
        applyDelivery({
          conversationId: ws,
          cardId,
          kind: { kind: "cardStarted", stage: "Creating revised reference picture" },
        });
      } catch (error) {
        dispatch({
          type: "notice_added",
          id: `img-err-${Date.now()}`,
          text: String(error),
          settingsAction: true,
        });
      }
    },
    [applyDelivery],
  );

  const approvePicture = useCallback(async (versionId: string) => {
    const ws = workspaceIdRef.current;
    if (!ws) return;
    try {
      await approveImageCmd(ws, versionId);
      dispatch({ type: "image_approved", versionId });
    } catch (error) {
      dispatch({
        type: "notice_added",
        id: `approve-err-${Date.now()}`,
        text: String(error),
      });
    }
  }, []);

  const cancelJob = useCallback(async (jobId: string) => {
    try {
      await invoke("cancel_job", { jobId });
    } catch (error) {
      setAnnounce(`That job couldn't be cancelled just now: ${String(error)}`);
    }
  }, []);

  const viewVersionById = useCallback(
    async (versionId: string) => {
      const ws = workspaceIdRef.current;
      if (!ws) return;
      const fresh = await refreshAssets(ws).catch(() => bundlesRef.current);
      const version = fresh.flatMap((b) => b.versions).find((v) => v.id === versionId);
      if (version) viewVersion(version);
    },
    [refreshAssets, viewVersion],
  );

  // --- Model menu (real catalog) ------------------------------------

  const loadCatalogs = useCallback(async () => {
    const chats = profiles.filter((p) => p.kind === "chat");
    const entries = await Promise.all(
      chats.map(async (p) => {
        try {
          const models = await invoke<{ modelId: string; visionCapable: boolean }[]>(
            "list_model_catalog",
            { profileId: p.id },
          );
          return [p.id, models] as const;
        } catch {
          return [p.id, [] as { modelId: string; visionCapable: boolean }[]] as const;
        }
      }),
    );
    setCatalogs(Object.fromEntries(entries));
  }, [profiles]);

  const pickChatModel = useCallback(
    async (profileId: string, modelId: string) => {
      try {
        const saved = await invoke<ProfileSummary>("set_chat_model", {
          profileId,
          modelId,
        });
        setProfiles((prev) => prev.map((p) => (p.id === saved.id ? saved : p)));
        // The command returns the DTO without options; keep the merge.
        setSelectedChat({ profileId: saved.id, modelId });
        setAnnounce(`Chatting with ${modelId} now.`);
      } catch (error) {
        setAnnounce(`That model couldn't be chosen: ${String(error)}`);
      }
    },
    [],
  );

  const modelMenu = useMemo(() => {
    const groups: ModelMenuGroup[] = chatProfiles.map((p) => {
      const catalog = catalogs[p.id] ?? [];
      const vision = catalog.filter((m) => m.visionCapable);
      const models =
        vision.length > 0
          ? vision.map((m) => ({ modelId: m.modelId, note: "Image + text" }))
          : p.modelId
            ? [{ modelId: p.modelId, note: "Saved model" }]
            : [];
      return {
        profileId: p.id,
        heading: `${p.label}${p.hasKey ? " · API key set" : " · No API key"}`,
        models,
      };
    });
    return {
      currentModelId: chatProfile?.modelId ?? null,
      groups,
      onPick: (profileId: string, modelId: string) => void pickChatModel(profileId, modelId),
      onOpenSettings: () => {
        setScreen("settings");
        setSettingsTab("models");
      },
      onRequestOpen: () => void loadCatalogs(),
    };
  }, [chatProfiles, catalogs, chatProfile, pickChatModel, loadCatalogs]);

  // --- Attach / import a reference picture ---------------------------

  const onImportedCard = useCallback(
    (cardId: string, versionId: string) => {
      const ws = workspaceIdRef.current;
      if (!ws) return;
      applyDelivery({
        conversationId: ws,
        cardId,
        kind: { kind: "cardMoved", versionId },
      });
      if (screenRef.current === "gallery") {
        setScreen("chat");
        setPendingCardVersionId(versionId);
      }
    },
    [applyDelivery],
  );
  const screenRef = useRef<Screen>("chat");
  screenRef.current = screen;

  const importByPath = useCallback(
    async (path: string) => {
      const ws = workspaceIdRef.current;
      if (!ws) return;
      try {
        const card = await importReferenceImage(ws, { path });
        if (card.versionId) onImportedCard(card.id, card.versionId);
      } catch (error) {
        dispatch({
          type: "notice_added",
          id: `attach-err-${Date.now()}`,
          text: String(error),
          settingsAction: true,
        });
        if (screenRef.current !== "chat") setScreen("chat");
      }
    },
    [onImportedCard],
  );

  const importByFile = useCallback(
    async (file: File) => {
      const ws = workspaceIdRef.current;
      if (!ws) return;
      try {
        const buffer = new Uint8Array(await file.arrayBuffer());
        let binary = "";
        const chunk = 0x8000;
        for (let i = 0; i < buffer.length; i += chunk) {
          binary += String.fromCharCode(...buffer.subarray(i, i + chunk));
        }
        const card = await importReferenceImage(ws, {
          dataBase64: btoa(binary),
          fileName: file.name,
        });
        if (card.versionId) onImportedCard(card.id, card.versionId);
      } catch (error) {
        dispatch({
          type: "notice_added",
          id: `attach-err-${Date.now()}`,
          text: String(error),
          settingsAction: true,
        });
        if (screenRef.current !== "chat") setScreen("chat");
      }
    },
    [onImportedCard],
  );

  const pickReferenceImage = useCallback(async () => {
    if (!workspaceIdRef.current) {
      setAnnounce("Open a chat first, then attach a picture there.");
      return;
    }
    if (isTauri()) {
      try {
        const { open } = await import("@tauri-apps/plugin-dialog");
        const picked = await open({
          multiple: false,
          filters: [{ name: "Images", extensions: ["png", "jpg", "jpeg", "gif", "webp"] }],
        });
        if (typeof picked === "string") {
          await importByPath(picked);
          return;
        }
        if (picked === null) return;
      } catch {
        // Fall through to the file input below.
      }
    }
    fileInputRef.current?.click();
  }, [importByPath]);

  // --- Gallery --------------------------------------------------------

  const refreshGallery = useCallback(async () => {
    setGalleryLoading(true);
    try {
      const gallery = await invoke<GalleryView>("list_gallery");
      const titles = new Map(workspaces.map((w) => [w.id, w.title]));
      // Use the freshest workspace list we have.
      setGalleryItems(buildGalleryItems(gallery.assets, gallery.imageCards, titles));
    } catch {
      setGalleryItems([]);
    } finally {
      setGalleryLoading(false);
    }
  }, [workspaces]);

  useEffect(() => {
    if (screen === "gallery") void refreshGallery();
  }, [screen, refreshGallery]);

  const openGalleryAsset = useCallback(
    async (item: GalleryAssetItem) => {
      setWorkspaceId(item.workspaceId);
      setScreen("chat");
      setPodiumFull(false);
      try {
        const fresh = await refreshAssets(item.workspaceId);
        await loadConversation(item.workspaceId);
        const version = fresh
          .flatMap((b) => b.versions)
          .find((v) => v.id === item.versionId);
        if (version) viewVersion(version);
      } catch (error) {
        setAnnounce(`That model couldn't be opened: ${String(error)}`);
      }
    },
    [refreshAssets, loadConversation, viewVersion],
  );

  const openGalleryImage = useCallback(
    async (item: GalleryImageItem) => {
      setWorkspaceId(item.workspaceId);
      setScreen("chat");
      setPendingCardVersionId(item.versionId);
      try {
        await refreshAssets(item.workspaceId);
        await loadConversation(item.workspaceId);
      } catch (error) {
        setAnnounce(`That picture couldn't be opened: ${String(error)}`);
      }
    },
    [refreshAssets, loadConversation],
  );

  // --- Derived layout state ------------------------------------------

  const isEmpty = loaded && chatState.items.length === 0;
  const podiumOpen = podiumShouldRender(podiumState);
  const sidebarScreen: SidebarScreen = screen === "chat" ? "chat" : screen;
  const currentStatus = generationRunning
    ? "Running"
    : selectedVersion
      ? "Ready"
      : null;

  const goChat = useCallback(() => setScreen("chat"), []);
  const goGallery = useCallback(() => setScreen("gallery"), []);
  const goSettings = useCallback(() => {
    setScreen("settings");
    setSettingsTab("models");
  }, []);

  // Esc leaves podium full view (the image modal handles its own Esc).
  useEffect(() => {
    if (!podiumFull) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setPodiumFull(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [podiumFull]);

  const handleTriangles = useCallback((n: number) => setTriangles(n), []);
  const handleFps = useCallback((n: number) => setFps(n), []);

  const selectedCard =
    selectedCardId !== null
      ? (() => {
          const found = chatState.items.find(
            (item) => item.type === "imageCard" && item.card.cardId === selectedCardId,
          );
          return found && found.type === "imageCard" ? found.card : null;
        })()
      : null;

  const chatComposer = (
    <Composer
      value={chatState.draft}
      onChange={(text) => dispatch({ type: "draft_changed", text })}
      onSend={() => void sendChat()}
      streaming={chatState.replyStreaming}
      onStop={() => {
        const ws = workspaceIdRef.current;
        if (ws) void stopReplyCmd(ws).catch(() => {});
      }}
      placeholder="Describe an asset, or drop a reference image"
      ariaLabel="Message Molly"
      onAttach={() => void pickReferenceImage()}
      onDropFile={(file) => void importByFile(file)}
      onDropPath={(path) => void importByPath(path)}
      focusNonce={composerFocusNonce}
    />
  );

  const mainComposer = (
    <Composer
      value={chatState.draft}
      onChange={(text) => dispatch({ type: "draft_changed", text })}
      onSend={() => void sendChat()}
      streaming={chatState.replyStreaming}
      onStop={() => {
        const ws = workspaceIdRef.current;
        if (ws) void stopReplyCmd(ws).catch(() => {});
      }}
      placeholder="Describe an asset, or drop a reference image"
      ariaLabel="Describe what you want to make"
      onAttach={() => void pickReferenceImage()}
      onDropFile={(file) => void importByFile(file)}
      onDropPath={(path) => void importByPath(path)}
      modelMenu={modelMenu}
      topRow={<ComposerContextRow connected={chatProfile !== null} />}
      focusNonce={composerFocusNonce}
    />
  );

  const connectCard = (
    <div className="connect-card">
      <div className="connect-card-text">
        <p className="connect-card-title">Molly needs a model before it can make anything</p>
        <p className="connect-card-body">
          Connect a vision-capable language model and a 3D model. Anything you type is kept
          while you set up.
        </p>
      </div>
      <button
        type="button"
        className="btn btn-primary connect-card-btn"
        onClick={() => {
          setScreen("settings");
          setSettingsTab("models");
        }}
      >
        Connect a model
      </button>
    </div>
  );

  const sidebar = (
    <Sidebar
      screen={sidebarScreen}
      workspaces={workspaces}
      currentId={workspaceId}
      collapsed={sidebarCollapsed}
      onToggleCollapsed={() => setSidebarCollapsed((v) => !v)}
      onHome={goChat}
      onGallery={goGallery}
      onSettings={goSettings}
      onNewChat={() => void newChat()}
      onSelect={(id) => void selectWorkspace(id)}
      onRename={(id, title) => void renameWorkspace(id, title)}
      currentStatus={screen === "chat" ? currentStatus : null}
      currentStatusTone={generationRunning ? "running" : selectedVersion ? "success" : "muted"}
    />
  );

  let content: React.ReactNode;
  if (screen === "gallery") {
    content = (
      <main className="main-panel" aria-label="Gallery">
        <Gallery
          items={galleryItems}
          loading={galleryLoading}
          imageUrlFor={getImageData}
          onOpenImage={(item) => void openGalleryImage(item)}
          onOpenAsset={(item) => void openGalleryAsset(item)}
          composer={
            <Composer
              value={galleryDraft}
              onChange={setGalleryDraft}
              onSend={() => void startNewChatWithText(galleryDraft)}
              placeholder="Describe something new"
              ariaLabel="Describe something new"
              onAttach={() => void pickReferenceImage()}
              onDropFile={(file) => void importByFile(file)}
              onDropPath={(path) => void importByPath(path)}
            />
          }
        />
      </main>
    );
  } else if (screen === "settings") {
    content = (
      <main className="main-panel main-panel-scroll" aria-label="Settings">
        {settingsTab === "models" ? (
          <ModelsSettings
            onOpenAppearance={() => setSettingsTab("appearance")}
            onChanged={() => void loadProfiles()}
          />
        ) : (
          <Appearance
            theme={theme}
            onPick={pickTheme}
            onOpenModels={() => setSettingsTab("models")}
          />
        )}
      </main>
    );
  } else {
    content = (
      <>
        {!podiumFull ? (
          <main className="main-panel" aria-label="Your workspace">
            <div className="main-head">
              {isEmpty ? (
                <span />
              ) : (
                <span className="main-head-title">{currentWorkspace?.title ?? ""}</span>
              )}
              <button
                type="button"
                className="icon-btn main-head-toggle"
                aria-label={podiumOpen ? "Collapse podium" : "Open podium"}
                aria-pressed={podiumOpen}
                onClick={() =>
                  dispatchPodium({ type: "set_open", open: !podiumOpen })
                }
              >
                <PanelIcon size={18} />
              </button>
            </div>
            {!loaded ? (
              <div className="opening">
                <p className="screen-muted">Loading your workspace…</p>
              </div>
            ) : isEmpty ? (
              <div className="opening">
                <div className="opening-center">
                  <span className="opening-icon" aria-hidden="true">
                    <CubeIcon size={28} />
                  </span>
                  <h1 className="opening-title">What would you like to make?</h1>
                  <div className="example-chips">
                    {EXAMPLE_CHIPS.map((chip) => (
                      <button
                        key={chip}
                        type="button"
                        className="example-chip"
                        onClick={() => {
                          dispatch({ type: "draft_changed", text: chip });
                          setComposerFocusNonce((n) => n + 1);
                        }}
                      >
                        {chip}
                      </button>
                    ))}
                  </div>
                </div>
                <div className="opening-composer">
                  {chatProfile ? mainComposer : connectCard}
                </div>
              </div>
            ) : (
              <>
                <Conversation
                  items={chatState.items}
                  briefConfirmed={briefConfirmed}
                  onSaveBrief={(brief) => void saveBriefForm(brief)}
                  onConfirmBrief={(brief) => void confirmMake(brief)}
                  onReferenceBrief={(brief) => void createReference(brief)}
                  onOpenImageCard={setSelectedCardId}
                  onApproveImage={(versionId) => void approvePicture(versionId)}
                  onCancelJob={(jobId) => void cancelJob(jobId)}
                  onViewVersion={(versionId) => void viewVersionById(versionId)}
                  onOpenSettings={goSettings}
                />
                <div className="conversation-composer">{chatComposer}</div>
              </>
            )}
          </main>
        ) : null}
        {podiumOpen ? (
          <Podium
            bundles={bundles}
            selectedVersion={selectedVersion}
            selectedVersionId={podiumState.selectedVersionId}
            viewerUrl={glbUrl}
            triangles={triangles}
            fps={fps}
            generationRunning={generationRunning}
            fpsCap={podiumFpsCap(podiumState)}
            busy={busy}
            full={podiumFull}
            showHud={showHud}
            exportOutcome={exportOutcome}
            onSelectVersion={(version) => viewVersion(version)}
            onCollapse={() => {
              dispatchPodium({ type: "set_open", open: false });
              setPodiumFull(false);
            }}
            onToggleFull={() => setPodiumFull((v) => !v)}
            onExportSelected={() => {
              if (selectedVersion) void exportVersion(selectedVersion);
            }}
            onExportOriginal={() => {
              if (selectedVersion) void exportVersion(selectedVersion, true);
            }}
            onShowInFolder={() => void showExportInFolder()}
            onDismissExport={() => setExportOutcome(null)}
            onTriangles={handleTriangles}
            onFps={handleFps}
          />
        ) : null}
      </>
    );
  }

  return (
    <div className={podiumFull ? "app-shell podium-full" : "app-shell"}>
      {sidebar}
      {content}
      {selectedCard ? (
        <ImageModal
          card={selectedCard}
          onClose={() => setSelectedCardId(null)}
          onComment={(region, comment, versionId) => {
            void sendImageComment(selectedCard.cardId, versionId, region, comment);
          }}
          onApprove={(versionId) => void approvePicture(versionId)}
          onFetchData={getImageData}
        />
      ) : null}
      <input
        ref={fileInputRef}
        type="file"
        accept="image/png,image/jpeg,image/gif,image/webp"
        className="sr-only"
        aria-hidden="true"
        tabIndex={-1}
        onChange={(event) => {
          const file = event.target.files?.[0];
          if (file) void importByFile(file);
          event.target.value = "";
        }}
      />
      <span className="sr-only" role="status" aria-live="polite">
        {announce}
        {selectedVersion && screen === "chat"
          ? ` Version ${selectedVersion.versionNumber}, ${selectedVersion.traits.triangleCount.toLocaleString()} triangles, ${traitSummary(selectedVersion.traits)}.`
          : ""}
      </span>
    </div>
  );
}

function convertFileSrcSafe(path: string): string {
  try {
    return convertFileSrc(path);
  } catch {
    return "";
  }
}
