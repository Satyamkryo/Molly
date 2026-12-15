import {
  useCallback,
  useEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
  type CSSProperties,
} from "react";
import { convertFileSrc, invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import ModelsSettings from "./settings/ModelsSettings";
import Appearance from "./settings/Appearance";
import Podium from "./podium/Podium";
import Sidebar, { type SidebarScreen } from "./ui/Sidebar";
import ResizeHandle, {
  limitToChatRoom,
  loadPanelWidths,
  savePanelWidths,
  PODIUM_WIDTH_DEFAULT,
  PODIUM_WIDTH_MAX,
  PODIUM_WIDTH_MIN,
  SIDEBAR_WIDTH_DEFAULT,
  SIDEBAR_WIDTH_MAX,
  SIDEBAR_WIDTH_MIN,
  type PanelWidths,
} from "./ui/ResizeHandle";
import Composer, { ComposerContextRow } from "./ui/Composer";
import Gallery, {
  buildGalleryItems,
  type GalleryAssetItem,
  type GalleryImageItem,
  type GalleryItem,
} from "./ui/Gallery";
import { chatTitleFromUserText, selectChatProfile, startupChatId } from "./ui/chatModel";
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
  suggestChatTitle,
  startReferenceImage,
  stopReply as stopReplyCmd,
  updateBrief,
} from "./agents/chat";
import {
  chatReducer,
  hasWorkInFlight,
  initialChatState,
  settledJobEvents,
  type Brief,
  type DeliveryEvent,
  type Region,
} from "./chat/reducer";
import {
  HOME_DRAFT_KEY,
  draftKeyFor,
  loadDraftCache,
  saveDraftCache,
  withDraft,
  type DraftCache,
} from "./chat/drafts";
import { applyTheme, loadTheme, themeIds, type ThemeId } from "./design-system/tokens";
import { screenSeed, themeSeed, type SeedScreen } from "./dev/screenSeed";

interface Workspace {
  id: string;
  title: string;
  createdAtMs: number;
  updatedAtMs: number;
  /** Persisted messages; 0 means the chat never started and it
   *  stays out of the sidebar list. */
  messageCount: number;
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
  activeChat?: boolean;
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

/** A newly added connection Molly asks Settings to show selected. */
interface SettingsFocus {
  slot: "chat" | "image" | "model";
  profileId: string;
  nonce: number;
}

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

/** App actions that move the user to another screen or chat. */
const NAVIGATION_ACTIONS = new Set([
  "open_settings",
  "open_gallery",
  "new_chat",
  // Also opens Settings on the new connection.
  "add_connection",
]);

export default function App() {
  const seed = useMemo(() => screenSeed(), []);
  const seedVp = useMemo(() => seedToScreen(seed), [seed]);
  const [screen, setScreen] = useState<Screen>(seedVp.screen);
  const [settingsTab, setSettingsTab] = useState<SettingsTab>(seedVp.tab);
  const [settingsFocus, setSettingsFocus] = useState<SettingsFocus | null>(null);
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [workspaceId, setWorkspaceId] = useState<string | null>(null);
  const [bundles, setBundles] = useState<AssetBundle[]>([]);
  const [profiles, setProfiles] = useState<ProfileSummary[]>([]);
  const [selectedChat] = useState<{ profileId: string; modelId: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [announce, setAnnounce] = useState("");
  const [triangles, setTriangles] = useState<number | null>(null);
  const [fps, setFps] = useState<number | null>(null);
  const [showHud, setShowHud] = useState(
    () =>
      import.meta.env.DEV &&
      typeof window !== "undefined" &&
      new URLSearchParams(window.location.search).has("measure"),
  );
  // Refs so the FPS breadcrumb fires on every sampling interval,
  // even when the rounded value is unchanged (React would bail out
  // of a same-value state update and the effect below would skip).
  const showHudRef = useRef(showHud);
  showHudRef.current = showHud;
  const trianglesRef = useRef<number | null>(null);
  trianglesRef.current = triangles;
  const [chatState, dispatch] = useReducer(chatReducer, initialChatState);
  const [podiumState, dispatchPodium] = useReducer(podiumReducer, initialPodiumState);
  const [podiumFull, setPodiumFull] = useState(false);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  // Home (new chat, not sent yet): no workspace exists for it until
  // the first message is sent, so nothing appears in the sidebar.
  const [atHome, setAtHome] = useState(false);
  // Unsent drafts per surface (home + each workspace), cached so
  // typing survives navigation and restarts until it is sent.
  const [drafts, setDrafts] = useState<DraftCache>(() => loadDraftCache());
  useEffect(() => {
    saveDraftCache(drafts);
  }, [drafts]);
  // Draggable sidebar/podium widths, persisted across restarts.
  const [panelWidths, setPanelWidths] = useState<PanelWidths>(() => loadPanelWidths());
  useEffect(() => {
    savePanelWidths(panelWidths);
  }, [panelWidths]);
  const [exportOutcome, setExportOutcome] = useState<ExportOutcomeView | null>(null);
  const [selectedCardId, setSelectedCardId] = useState<string | null>(null);
  const [pendingCardVersionId, setPendingCardVersionId] = useState<string | null>(null);
  const [briefConfirmed, setBriefConfirmed] = useState(false);
  const [confirmPending, setConfirmPending] = useState(false);
  const confirmPendingRef = useRef(false);
  const [theme, setTheme] = useState<ThemeId>(() => loadTheme());
  const [galleryItems, setGalleryItems] = useState<GalleryItem[]>([]);
  const [galleryLoading, setGalleryLoading] = useState(false);
  const [composerFocusNonce, setComposerFocusNonce] = useState(0);
  const [galleryDraft, setGalleryDraft] = useState("");
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const workspaceIdRef = useRef<string | null>(null);
  // Monotonic navigation counter: every conversation load (and
  // trip home) takes a fresh id, so a load superseded by navigating
  // away and back to the same workspace can never pass as current
  // again just because the workspace id matches once more.
  const navRequestRef = useRef(0);
  // At home there is no selected workspace: reads see null, so
  // every async continuation for the previous chat stands down.
  workspaceIdRef.current = atHome ? null : workspaceId;
  const atHomeRef = useRef(atHome);
  atHomeRef.current = atHome;
  const draftsRef = useRef<DraftCache>(drafts);
  draftsRef.current = drafts;
  const homeSendInFlightRef = useRef(false);
  // Identifies the newest turn: the composer unlocks as soon as a
  // reply's words finish, so an older turn still finishing its brief
  // update must never end a newer turn's streaming state.
  const turnSeqRef = useRef(0);
  // Synchronous selection: async continuations capture the workspace
  // they belong to and compare against this ref before updating
  // the visible transcript/viewer (see applyDelivery/sendText).
  const applyWorkspaceId = (id: string) => {
    workspaceIdRef.current = id;
    setWorkspaceId(id);
  };
  const bundlesRef = useRef<AssetBundle[]>([]);
  bundlesRef.current = bundles;
  const approvedRef = useRef<string | null>(null);
  approvedRef.current = chatState.approvedImageVersionId;
  const chatStateRef = useRef(chatState);
  chatStateRef.current = chatState;
  const seedAppliedRef = useRef(false);

  const chatProfiles = useMemo(() => profiles.filter((p) => p.kind === "chat"), [profiles]);
  // The persisted active chat connection (Settings save or the
  // composer menu) is the one the resolver will use; the home
  // banner keys off exactly this (see ui/chatModel).
  const chatProfile = useMemo(
    () => selectChatProfile(chatProfiles, selectedChat),
    [chatProfiles, selectedChat],
  );
  const generation3dProfileId = useMemo(() => {
    const gen = profiles.filter((p) => p.kind === "generation");
    const roleOf = (p: ProfileSummary): unknown => {
      try {
        return (JSON.parse(p_options(p)) as Record<string, unknown>).role;
      } catch {
        return undefined;
      }
    };
    // This card's own profiles only: a picture-card profile is
    // never silently used for 3D models. Legacy no-role profiles
    // still count (they answer for both until split by role).
    const own =
      gen.find((p) => roleOf(p) === "model" || roleOf(p) === "both") ??
      gen.find((p) => roleOf(p) === undefined || roleOf(p) === null);
    return own?.id ?? null;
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
  // the cache already applied a theme before first render. A valid
  // development seed wins over the stored theme, matching the
  // pre-render hydration in main.tsx (`themeSeed() ?? loadTheme()`);
  // with no seed, stored precedence is unchanged.
  useEffect(() => {
    if (!isTauri()) return;
    if (themeSeed()) return;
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
    // Scope every update to the workspace it belongs to: events for
    // an off-screen workspace must not touch the visible transcript
    // or viewer.
    const ownerWorkspaceId = delivery.conversationId;
    if (ownerWorkspaceId && workspaceIdRef.current !== ownerWorkspaceId) return;
    dispatch({ type: "delivery", event: delivery });
    const podiumAction = podiumActionForDelivery(delivery);
    if (podiumAction) dispatchPodium(podiumAction);
    const kind = delivery.kind;
    if (kind.kind === "cardMoved" && delivery.cardId && kind.versionId) {
      const cardId = delivery.cardId;
      const versionId = kind.versionId;
      void getImageData(versionId)
        .then((url) => {
          if (workspaceIdRef.current !== ownerWorkspaceId) return;
          dispatch({
            type: "image_data_loaded",
            cardId,
            versionId,
            imageDataUrl: url,
          });
        })
        .catch(() => {});
    }
  }, []);

  const refreshAssetsRef = useRef<
    (id: string, options?: { keepOpen?: boolean }) => Promise<AssetBundle[]>
  >(async () => []);
  // Every asset read is numbered. Only the newest read may replace
  // the asset data: an older read that resolves late (for example a
  // background poll begun before a delivery) would otherwise put
  // back data from before the newest version existed. Reads are
  // compared only within one workspace (a delivery in another chat
  // never cancels this chat's read). A superseded read hands its
  // caller the newest read's result; if that newer read fails, the
  // older successful result is applied instead, provided nothing
  // newer than it has been applied meanwhile.
  const assetsSeqRef = useRef(0);
  const assetsLatestRef = useRef(
    new Map<string, { seq: number; promise: Promise<AssetBundle[]> }>(),
  );
  const assetsAppliedRef = useRef(new Map<string, number>());
  const refreshAssets = useCallback((id: string, options?: { keepOpen?: boolean }) => {
    const seq = ++assetsSeqRef.current;
    const keepOpen = options?.keepOpen ?? false;
    const apply = (result: AssetBundle[]) => {
      // A refresh that resolves after the user switched elsewhere
      // must not overwrite the visible workspace's asset data.
      if (workspaceIdRef.current !== id) return;
      if ((assetsAppliedRef.current.get(id) ?? 0) > seq) return;
      assetsAppliedRef.current.set(id, seq);
      applyAssets(result, keepOpen);
    };
    const promise = (async (): Promise<AssetBundle[]> => {
      const result = await invoke<AssetBundle[]>("list_assets", { workspaceId: id });
      const latest = assetsLatestRef.current.get(id);
      if (latest && latest.seq !== seq) {
        return latest.promise.catch(() => {
          apply(result);
          return result;
        });
      }
      apply(result);
      return result;
    })();
    assetsLatestRef.current.set(id, { seq, promise });
    return promise;
  }, []);
  function applyAssets(result: AssetBundle[], keepOpen: boolean) {
    setBundles(result);
    dispatchPodium({
      type: "assets_loaded",
      keepOpen,
      versions: result.flatMap((bundle) =>
        bundle.versions
          .filter((v) => v.kind === "glb")
          .map((v) => ({
            versionId: v.id,
            assetId: v.assetId,
            versionNumber: v.versionNumber,
            createdAtMs: v.createdAtMs,
            delivered: v.delivered ?? false,
          })),
      ),
    });
  }
  refreshAssetsRef.current = refreshAssets;

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    if (!isTauri()) return;
    void listen<DeliveryEvent>("molly-delivery", (event) => {
      const delivery = event.payload;
      const kind = delivery.kind;
      if (kind.kind === "completed" && kind.versionId) {
        // Refresh before opening: the delivered version must exist
        // in the asset data before the podium selects it, so the
        // exact delivered version opens (never a latest-candidate
        // fallback from stale data). The owning workspace comes
        // from the event, not whichever workspace is on screen.
        const ws = delivery.conversationId;
        const versionId = kind.versionId;
        void refreshAssetsRef
          .current(ws)
          .then((fresh) => {
            applyDelivery(delivery);
            if (workspaceIdRef.current !== ws) return;
            const version = fresh
              .flatMap((b) => b.versions)
              .find((v) => v.id === versionId);
            if (version) {
              setAnnounce(
                `Your model is ready — Version ${version.versionNumber}.`,
              );
            }
          })
          .catch(() => applyDelivery(delivery));
        return;
      }
      applyDelivery(delivery);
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

  // --- Live store sync ------------------------------------------------
  // Job events drive the chat, but the store is the truth. After a
  // job event lands, and every few seconds while anything in this
  // chat is still being made, the open chat re-reads its picture
  // cards, models and jobs from the store, so new versions and
  // finished models appear without leaving the chat and coming back.
  const resyncBusyRef = useRef(false);
  // A re-read asked for while Molly is replying waits for the reply
  // to end: finished pictures, models and errors are held until then
  // (the same boundary the delivery queue keeps), never revealed
  // mid-reply by a poll.
  const resyncPendingRef = useRef<string | null>(null);
  const resyncWorkspace = useCallback(
    async (ws: string) => {
      if (!isTauri()) return;
      if (chatStateRef.current.replyStreaming) {
        resyncPendingRef.current = ws;
        return;
      }
      if (resyncBusyRef.current) return;
      resyncBusyRef.current = true;
      // The workspace id alone does not identify this read: leaving
      // and reselecting the same chat resets its event counters, so
      // a snapshot from before that must be dropped too.
      const navAtStart = navRequestRef.current;
      const stale = () =>
        workspaceIdRef.current !== ws || navRequestRef.current !== navAtStart;
      const heldForReply = () => {
        if (!chatStateRef.current.replyStreaming) return false;
        resyncPendingRef.current = ws;
        return true;
      };
      try {
        // Background refresh: never reopens a collapsed podium.
        await refreshAssetsRef.current(ws, { keepOpen: true }).catch(() => []);
        if (stale()) return;
        // Noted before the read: live card events after this point
        // are newer than the snapshot (see `cardEventSeq`).
        const readSeq = chatStateRef.current.eventSeq;
        const cards = await listImageCards(ws);
        const withVersions = await Promise.all(
          cards.map(async (c) => ({
            c,
            versions: await listImageCardVersions(c.id).catch(() => [] as string[]),
          })),
        );
        if (stale() || heldForReply()) return;
        const shownVersion = new Map<string, string | null>();
        for (const item of chatStateRef.current.items) {
          if (item.type === "imageCard") shownVersion.set(item.card.cardId, item.card.versionId);
        }
        dispatch({
          type: "cards_synced",
          readSeq,
          cards: withVersions.map(({ c, versions }) => ({
            cardId: c.id,
            versionId: c.versionId,
            state: c.state === "ready" || c.state === "failed" ? c.state : "creating",
            stage: c.stage,
            percent: c.progressPercent,
            versions,
            approvedVersionId: c.approvedVersionId ?? null,
            error: c.error ?? null,
          })),
        });
        for (const { c } of withVersions) {
          const versionId = c.versionId;
          if (!versionId || shownVersion.get(c.id) === versionId) continue;
          void getImageData(versionId)
            .then((url) => {
              if (stale()) return;
              dispatch({ type: "image_data_loaded", cardId: c.id, versionId, imageDataUrl: url });
            })
            .catch(() => {});
        }
        const jobs = await listJobs(ws);
        if (stale() || heldForReply()) return;
        for (const event of settledJobEvents(chatStateRef.current, ws, jobs)) {
          applyDelivery(event);
        }
      } catch {
        // Best effort: the next event or tick tries again.
      } finally {
        resyncBusyRef.current = false;
      }
    },
    [applyDelivery],
  );
  const resyncRef = useRef(resyncWorkspace);
  resyncRef.current = resyncWorkspace;

  // Run a re-read held back during a reply as soon as it ends.
  const replyStreamingNow = chatState.replyStreaming;
  useEffect(() => {
    if (replyStreamingNow) return;
    const pending = resyncPendingRef.current;
    if (!pending) return;
    resyncPendingRef.current = null;
    if (workspaceIdRef.current === pending) void resyncRef.current(pending);
  }, [replyStreamingNow]);

  useEffect(() => {
    if (!isTauri()) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    void listen<DeliveryEvent>("molly-delivery", (event) => {
      const delivery = event.payload;
      if (delivery.kind.kind === "progress") return;
      if (workspaceIdRef.current !== delivery.conversationId) return;
      // Settle shortly after the event so the store write it
      // reports is visible; bursts collapse into one re-read.
      if (timer) clearTimeout(timer);
      const ws = delivery.conversationId;
      timer = setTimeout(() => void resyncRef.current(ws), 400);
    })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
      unlisten?.();
    };
  }, []);

  const workInFlight = hasWorkInFlight(chatState);
  useEffect(() => {
    if (!workInFlight || !workspaceId) return;
    const ws = workspaceId;
    const tick = setInterval(() => void resyncRef.current(ws), 3000);
    return () => clearInterval(tick);
  }, [workInFlight, workspaceId]);

  const loadConversation = useCallback(
    async (id: string) => {
      const requestId = ++navRequestRef.current;
      const isCurrent = () =>
        navRequestRef.current === requestId && workspaceIdRef.current === id;
      dispatch({ type: "reset" });
      dispatchPodium({ type: "reset_running" });
      setBriefConfirmed(false);
      setSelectedCardId(null);
      try {
        const messages = await listMessages(id);
        if (!isCurrent()) return;
        if (messages.length > 0) dispatch({ type: "history_loaded", messages });
        const brief = await getBrief(id);
        if (!isCurrent()) return;
        if (brief) dispatch({ type: "brief_proposed", brief });
        const cards = await listImageCards(id);
        if (!isCurrent()) return;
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
          if (!isCurrent()) return;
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
              // Restore the saved approval: an earlier approved
              // picture stays approved (and usable) across reloads,
              // distinct from a newer unapproved revision.
              approvedVersionId: c.approvedVersionId ?? null,
              error: c.error ?? null,
            })),
          });
          for (const card of cards) {
            if (card.versionId) {
              const versionId = card.versionId;
              void getImageData(versionId)
                .then((url) => {
                  if (!isCurrent()) return;
                  // Pixels only: the approved reference was already
                  // restored by cards_loaded above and must not be
                  // moved by this thumbnail arriving.
                  dispatch({
                    type: "image_data_loaded",
                    cardId: card.id,
                    versionId,
                    imageDataUrl: url,
                  });
                })
                .catch(() => {});
            }
          }
        }
        // Still-running jobs from the store become job cards again.
        // Only jobs holding an active worker (running) are restored
        // as running cards. Jobs waiting in `needs_recovery` keep
        // their marker and are never resubmitted automatically, and
        // recovered-but-unsubmitted pending jobs have no worker that
        // will ever claim them, so neither may be restored as
        // running (no `jobStarted` for them) until explicitly
        // resolved or restarted by the user.
        if (!isCurrent()) return;
        try {
          const jobs = await listJobs(id);
          if (!isCurrent()) return;
          for (const job of jobs) {
            if (job.toolId !== "generate") continue;
            if (job.status !== "running") continue;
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

  // First load: workspaces. No workspace is created up front —
  // the app always opens on the home surface, and a
  // chat only comes into being (and appears in the sidebar) when
  // its first message is sent.
  useEffect(() => {
    let cancelled = false;
    // Startup owns no navigation of its own: capture the current
    // token and let the startup `loadConversation` below perform
    // the one increment. Later user navigation increments again
    // and must win over this restoration.
    const startupRequest = navRequestRef.current;
    const startupCurrent = (expectedId: string | null) => {
      if (cancelled) return false;
      // Startup's own load is at most one increment ahead (its
      // `loadConversation`); anything beyond that is later user
      // navigation and invalidates startup work.
      const advanced = navRequestRef.current - startupRequest;
      if (advanced < 0 || advanced > 1) return false;
      if (expectedId != null && workspaceIdRef.current !== expectedId) return false;
      return true;
    };
    void (async () => {
      try {
        const list = await invoke<Workspace[]>("list_workspaces");
        if (!startupCurrent(null)) return;
        setWorkspaces(list);
        // The app always opens on the home screen; chats stay in
        // the sidebar. Only a dev screenshot seed opens a chat.
        const firstId = startupChatId(list, seed);
        const first = firstId ? (list.find((w) => w.id === firstId) ?? null) : null;
        if (!first) {
          setAtHome(true);
          // Restore the home surface's cached draft from the
          // persisted draft cache loaded at startup.
          if (startupCurrent(null)) {
            dispatch({
              type: "draft_changed",
              text: draftsRef.current[HOME_DRAFT_KEY] ?? "",
            });
          }
          if (startupCurrent(null)) setLoaded(true);
          return;
        }
        applyWorkspaceId(first.id);
        await refreshAssets(first.id);
        await loadConversation(first.id);
        // Restore that workspace's cached draft (the load above
        // reset the conversation, draft included).
        if (startupCurrent(first.id)) {
          dispatch({
            type: "draft_changed",
            text: draftsRef.current[first.id] ?? "",
          });
        }
        if (startupCurrent(first.id)) setLoaded(true);
        // Dev screenshot seed: settle the podium/modal for the
        // requested screen after the real load above.
        if (startupCurrent(first.id) && seed && !seedAppliedRef.current) {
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
        if (startupCurrent(null)) setLoaded(true);
      }
    })();
    return () => {
      cancelled = true;
    };
    // Load once on mount; seed only reads the loaded state after.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Measurement mode (scripts/measure-m0.ps1): enabled by the
  // ?measure HUD flag or MOLLY_MEASURE=1 in the app environment.
  // After a settling delay (the script samples the idle working
  // set in that window) it drives the real flows — inspect + offscreen
  // render in the core, a chat turn with first-token timing, and the
  // 1M-triangle test GLB seeded as a stored version and opened in
  // the viewer — emitting M0_MEASURE breadcrumbs as it goes. The
  // script errors out when any required breadcrumb never arrives.
  const measureStartedRef = useRef(false);
  useEffect(() => {
    if (!isTauri()) return;
    void invoke<boolean>("measure_enabled")
      .then((enabled) => {
        if (enabled) setShowHud(true);
      })
      .catch(() => {});
  }, []);
  useEffect(() => {
    if (!showHud || !loaded || measureStartedRef.current) return;
    measureStartedRef.current = true;
    const measure = async () => {
      // A fresh home has no workspace yet (one is only created by
      // the first send); measurement creates its own.
      let ws = workspaceId;
      if (!ws) {
        const created = await invoke<Workspace>("create_workspace", {
          title: "Measure",
        });
        ws = created.id;
        setWorkspaces((prev) => [...prev, created]);
        setAtHome(false);
        applyWorkspaceId(ws);
        await refreshAssets(ws);
      }
      await new Promise((resolve) => setTimeout(resolve, 6000));
      const breadcrumb = async (label: string, value: number, triangles: number | null = null) => {
        await invoke("spike_measure", { label, value, triangles }).catch(() => {});
      };
      try {
        const path = await invoke<string>("test_glb_path");
        const info = await invoke<{ triangles: number }>("inspect_glb", { path });
        await breadcrumb("glb_loaded_triangles_rust", info.triangles);
        // Chat timing through the normal send flow.
        dispatch({
          type: "user_sent",
          id: `measure-${Date.now()}`,
          text: "Measure ping: say hello.",
        });
        const started = performance.now();
        let firstTokenMs: number | null = null;
        try {
          const dto = await sendMessage(ws, "Measure ping: say hello.", (token) => {
            if (firstTokenMs === null) {
              firstTokenMs = performance.now() - started;
              void breadcrumb("chat_first_token_ms", firstTokenMs);
            }
            dispatch({ type: "token", text: token });
          });
          if (dto.brief) dispatch({ type: "brief_proposed", brief: dto.brief });
        } catch {
          // No chat model connected: the chat breadcrumbs simply
          // never arrive and the measurement script reports that.
        } finally {
          dispatch({ type: "reply_ended" });
        }
        await breadcrumb("chat_total_ms", performance.now() - started);
        // Offscreen render in the core (it prints its own breadcrumb).
        await invoke("render_offscreen", { path });
        // Seed the test GLB as a stored version and open it in the
        // viewer; the fps effect below reports viewer breadcrumbs.
        const seeded = await invoke<{ versionId: string; assetId: string }>(
          "measure_seed_test_glb",
          { workspaceId: ws },
        );
        await refreshAssets(ws);
        dispatchPodium({
          type: "select_version",
          versionId: seeded.versionId,
          assetId: seeded.assetId,
          open: true,
        });
      } catch (error) {
        // Surfaced by the script as missing measurements.
        console.error("measure mode failed", error);
      }
    };
    void measure();
  }, [showHud, loaded, workspaceId, refreshAssets]);
  // FPS breadcrumbs are emitted directly in `handleFps` on every
  // sampling interval (see above), not via a state effect, so
  // stable FPS still records a sample each interval.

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
    // Shared entry to the GLB viewer: only model versions may
    // reach useGLTF — image-kind versions open in the image modal.
    if (version.kind !== "glb") return;
    dispatchPodium({
      type: "select_version",
      versionId: version.id,
      assetId: version.assetId,
      open,
    });
    setScreen("chat");
  }, []);

  // --- Draft cache + surface switching -------------------------------
  // The composer draft belongs to the visible surface (home or one
  // workspace). Leaving a surface caches its draft; arriving
  // restores that surface's draft, so unsent text survives trips
  // to other chats and back. Sending clears the cache entry.

  const stashCurrentDraft = useCallback((): DraftCache => {
    const key = draftKeyFor(atHomeRef.current, workspaceIdRef.current);
    // An empty composer here usually means a conversation load
    // just reset the state (its draft restore is still pending),
    // while typing already persists every edit under this key —
    // stashing "" would delete the saved draft. Preserve it.
    if (chatStateRef.current.draft.length === 0) {
      return draftsRef.current;
    }
    const next = withDraft(draftsRef.current, key, chatStateRef.current.draft);
    draftsRef.current = next;
    setDrafts(next);
    return next;
  }, []);

  const clearDraft = useCallback((key: string) => {
    const next = withDraft(draftsRef.current, key, "");
    draftsRef.current = next;
    setDrafts(next);
  }, []);

  const restoreDraft = useCallback((key: string) => {
    dispatch({ type: "draft_changed", text: draftsRef.current[key] ?? "" });
  }, []);

  // Typing persists the edit under the active surface's draft key
  // immediately, so an unsent draft survives navigation and
  // restarts alike (not only a stash on the way out). Sending
  // still clears only the sent surface's entry (see sendText).
  const onDraftChange = useCallback((text: string) => {
    dispatch({ type: "draft_changed", text });
    const key = draftKeyFor(atHomeRef.current, workspaceIdRef.current);
    const next = withDraft(draftsRef.current, key, text);
    draftsRef.current = next;
    setDrafts(next);
  }, []);

  const goHome = useCallback(() => {
    const next = stashCurrentDraft();
    // Going home is a navigation too: any in-flight conversation
    // load is stale from here on.
    navRequestRef.current += 1;
    setScreen("chat");
    setAtHome(true);
    setPodiumFull(false);
    setExportOutcome(null);
    setSelectedCardId(null);
    setBriefConfirmed(false);
    setBundles([]);
    dispatch({ type: "reset" });
    dispatchPodium({ type: "reset_running" });
    dispatch({ type: "draft_changed", text: next[HOME_DRAFT_KEY] ?? "" });
    setComposerFocusNonce((n) => n + 1);
  }, [stashCurrentDraft]);

  const selectWorkspace = useCallback(
    async (id: string) => {
      stashCurrentDraft();
      setAtHome(false);
      applyWorkspaceId(id);
      setPodiumFull(false);
      setExportOutcome(null);
      setScreen("chat");
      setBusy(true);
      try {
        await refreshAssets(id);
        await loadConversation(id);
        if (workspaceIdRef.current === id) restoreDraft(id);
      } catch (error) {
        setAnnounce(`Could not load that workspace: ${String(error)}`);
      } finally {
        setBusy(false);
      }
    },
    [refreshAssets, loadConversation, stashCurrentDraft, restoreDraft],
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

  // New chat is just the home surface: nothing is created (or
  // listed) until the first message is actually sent.
  const newChat = useCallback(() => {
    goHome();
  }, [goHome]);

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

  const refreshWorkspaces = useCallback(async () => {
    try {
      const list = await invoke<Workspace[]>("list_workspaces");
      setWorkspaces(list);
    } catch {
      // Best effort: counts/titles refresh on the next load.
    }
  }, []);

  // Executes a consented app-control action Molly requested in
  // chat (navigation, theme, new chat, generation-model switch,
  // new connection). The backend allowlist + consent gate already
  // ran — model switches and connection creation are applied in
  // the store there; here we refresh profile state and navigate.
  // Anything not listed here is ignored.
  async function applyAppAction(action: {
    action: string;
    value: string | null;
    profileId: string | null;
  }) {
    switch (action.action) {
      case "open_settings":
        setScreen("settings");
        setSettingsTab("models");
        break;
      case "open_gallery":
        setScreen("gallery");
        break;
      case "new_chat":
        newChat();
        break;
      case "set_theme":
        if (
          action.value &&
          (themeIds as readonly string[]).includes(action.value)
        ) {
          pickTheme(action.value as ThemeId);
        }
        break;
      case "switch_image_model":
      case "switch_3d_model":
        await loadProfiles();
        if (action.value) {
          setAnnounce(
            action.action === "switch_image_model"
              ? `I'll use ${action.value} for pictures from now on.`
              : `I'll use ${action.value} for 3D models from now on.`,
          );
        }
        break;
      case "add_connection":
        if (
          action.profileId &&
          (action.value === "chat" || action.value === "image" || action.value === "model")
        ) {
          setScreen("settings");
          setSettingsTab("models");
          setSettingsFocus({
            slot: action.value,
            profileId: action.profileId,
            nonce: Date.now(),
          });
          await loadProfiles();
        }
        break;
      default:
        // report_status: Molly already answered from the redacted
        // connection view in her reply; nothing to execute.
        break;
    }
  }

  const sendText = useCallback(
    async (wsId: string, text: string) => {
      const isFirstTurn = !chatStateRef.current.items.some(
        (item) => item.type === "user",
      );
      clearDraft(wsId);
      dispatch({
        type: "user_sent",
        id: `u-${Date.now()}-${Math.floor(Math.random() * 1e6)}`,
        text,
      });
      const stillSelected = () => workspaceIdRef.current === wsId;
      const turnId = ++turnSeqRef.current;
      let replyClosed = false;
      const endReply = () => {
        if (replyClosed) return;
        replyClosed = true;
        if (stillSelected() && turnSeqRef.current === turnId) {
          dispatch({ type: "reply_ended" });
        }
      };
      // The first exchange names the chat: a polished title from the
      // user's first message, asked for once the reply's words are
      // out so it never delays Molly's answer. The core redacts the
      // message first and falls back to the plain first-message
      // title, so a pasted secret can never become a chat name.
      // Only a reply that was admitted and finished (not stopped, not
      // failed) asks the chat service for a title, once the turn has
      // returned; otherwise the chat is named locally from the stored,
      // already-redacted first message and nothing is sent.
      let titleStarted = false;
      const nameChat = (askService: boolean) => {
        if (!isFirstTurn || titleStarted) return;
        titleStarted = true;
        void (async () => {
          let title = "";
          try {
            if (!askService) throw new Error("named locally");
            title = (await suggestChatTitle(wsId)).trim();
          } catch {
            try {
              const messages = await listMessages(wsId);
              const firstUser = messages.find((m) => m.role === "user");
              if (firstUser) title = chatTitleFromUserText(firstUser.content);
            } catch {
              title = "";
            }
          }
          try {
            if (title) await renameWorkspace(wsId, title);
          } finally {
            await refreshWorkspaces();
          }
        })();
      };
      try {
        const dto = await sendMessage(
          wsId,
          text,
          (token) => {
            if (!stillSelected()) return;
            dispatch({ type: "token", text: token });
          },
          endReply,
        );
        // A stopped reply is not a finished one: name the chat
        // locally rather than ask the chat service.
        nameChat(!dto.stopped);
        if (!stillSelected()) return;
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
        if (dto.secretRemoved) {
          dispatch({
            type: "notice_added",
            id: `secret-${Date.now()}`,
            text: "I removed a secret from that message before saving it. Enter keys in Settings → Models instead — please don't paste them here.",
            settingsAction: true,
          });
        }
        if (dto.appActionNotice) {
          dispatch({
            type: "notice_added",
            id: `app-action-${Date.now()}`,
            text: dto.appActionNotice,
            settingsAction: true,
            title:
              dto.appAction?.action === "add_connection" ? "Connection added" : undefined,
          });
        }
        if (dto.appAction) {
          // The composer unlocks before this result arrives, so a
          // newer message may already be underway: a late request
          // to move elsewhere (new chat, Settings, Gallery) from an
          // older turn must not pull the user away from it.
          const navigates = NAVIGATION_ACTIONS.has(dto.appAction.action);
          if (!navigates || turnSeqRef.current === turnId) {
            void applyAppAction(dto.appAction);
          } else if (dto.appAction.action === "add_connection") {
            // The consented connection exists; show it in the lists
            // without moving the user off their newer message.
            void loadProfiles();
          }
        }
      } catch (error) {
        nameChat(false);
        if (!stillSelected()) return;
        const message = String(error);
        dispatch({
          type: "notice_added",
          id: `err-${Date.now()}`,
          text: message,
          settingsAction: message.includes("Connect a model"),
        });
      } finally {
        endReply();
        // First send makes the chat listable; refresh counts even
        // if the user already switched away mid-turn.
        if (isFirstTurn) void refreshWorkspaces();
      }
    },
    [clearDraft, renameWorkspace, refreshWorkspaces, loadProfiles],
  );

  const sendChat = useCallback(async () => {
    const text = chatStateRef.current.draft.trim();
    if (!text || chatStateRef.current.replyStreaming) return;
    if (atHomeRef.current) {
      // First send from home creates the chat (and its sidebar
      // entry) right now — not before.
      if (homeSendInFlightRef.current) return;
      homeSendInFlightRef.current = true;
      try {
        // Neutral title at creation: the real name is derived
        // after the turn from the redacted transcript text (see
        // sendText), never from the raw first message.
        const created = await createWorkspace("New chat");
        if (!created) return;
        clearDraft(HOME_DRAFT_KEY);
        setAtHome(false);
        atHomeRef.current = false;
        applyWorkspaceId(created.id);
        setScreen("chat");
        await refreshAssets(created.id);
        await loadConversation(created.id);
        await sendText(created.id, text);
      } finally {
        homeSendInFlightRef.current = false;
      }
      return;
    }
    const ws = workspaceIdRef.current;
    if (!ws) return;
    await sendText(ws, text);
  }, [createWorkspace, clearDraft, refreshAssets, loadConversation, sendText]);

  const startNewChatWithText = useCallback(
    async (text: string) => {
      const trimmed = text.trim();
      if (!trimmed || busy) return;
      setBusy(true);
      try {
        stashCurrentDraft();
        const created = await createWorkspace("New chat");
        if (!created) return;
        setGalleryDraft("");
        setAtHome(false);
        applyWorkspaceId(created.id);
        setScreen("chat");
        await refreshAssets(created.id);
        await loadConversation(created.id);
        await sendText(created.id, trimmed);
      } finally {
        setBusy(false);
      }
    },
    [
      busy,
      createWorkspace,
      refreshAssets,
      loadConversation,
      sendText,
      stashCurrentDraft,
    ],
  );

  const exportVersion = useCallback(
    async (version: AssetVersion, exactOriginal = false) => {
      if (busy) return;
      const ws = workspaceIdRef.current;
      setBusy(true);
      try {
        const outcome = await invoke<ExportOutcome>("export_asset_version", {
          versionId: version.id,
          exactOriginal,
        });
        if (workspaceIdRef.current !== ws) return;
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

  // Export a finished model straight from its chat card. Like the
  // podium button, this runs only on the user's own click.
  const exportFromChat = useCallback(
    async (versionId: string) => {
      const ws = workspaceIdRef.current;
      if (!ws || busy) return;
      setBusy(true);
      try {
        const outcome = await invoke<ExportOutcome>("export_asset_version", {
          versionId,
          exactOriginal: false,
        });
        // Feedback belongs to the chat it was asked from: a chat the
        // user moved to meanwhile must not show it.
        if (workspaceIdRef.current !== ws) return;
        setExportOutcome({ fileName: outcome.fileName, path: outcome.record.path });
        const folder = outcome.record.path.replace(/[\\/][^\\/]*$/, "");
        dispatch({
          type: "notice_added",
          id: `export-${Date.now()}`,
          text: `Exported ${outcome.fileName} to ${folder}.`,
        });
      } catch (error) {
        if (workspaceIdRef.current !== ws) return;
        dispatch({
          type: "notice_added",
          id: `export-err-${Date.now()}`,
          text: `That export didn't work: ${String(error)}`,
        });
      } finally {
        setBusy(false);
      }
    },
    [busy],
  );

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
        // Propagate: callers that start generation must stop here
        // rather than proceed on an unsaved brief.
        throw error;
      }
    },
    [],
  );

  const confirmMake = useCallback(
    async (brief: Brief) => {
      const ws = workspaceIdRef.current;
      if (!ws || busy) return;
      // One confirmation at a time: the ref is set synchronously
      // before the first await (state alone would lag a fast
      // second click), and released in finally.
      if (confirmPendingRef.current) return;
      confirmPendingRef.current = true;
      setConfirmPending(true);
      try {
        try {
          await saveBriefForm(brief);
        } catch {
          // Notice already shown by saveBriefForm; do not start.
          return;
        }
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
      } finally {
        confirmPendingRef.current = false;
        setConfirmPending(false);
      }
    },
    [busy, generation3dProfileId, saveBriefForm],
  );

  const createReference = useCallback(
    async (brief: Brief) => {
      const ws = workspaceIdRef.current;
      if (!ws) return;
      try {
        await saveBriefForm(brief);
      } catch {
        // Notice already shown by saveBriefForm; do not start.
        return;
      }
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
      // Apply only to the workspace approval began in: if the
      // user switched away while the command ran, discard the
      // result rather than marking anything in the newly selected
      // workspace (whose cards_loaded state already restored its
      // own persisted approval).
      if (workspaceIdRef.current !== ws) return;
      dispatch({ type: "image_approved", versionId });
    } catch (error) {
      if (workspaceIdRef.current !== ws) return;
      dispatch({
        type: "notice_added",
        id: `approve-err-${Date.now()}`,
        text: String(error),
      });
    }
  }, []);

  const cancelJob = useCallback(async (jobId: string) => {
    const ws = workspaceIdRef.current;
    try {
      const outcome = await invoke<{ message: string }>("cancel_job", { jobId });
      // The store row is terminal now, but a reconstructed card has
      // no active worker to deliver the terminal event — settle the
      // local card at once so it stops showing as running. A live
      // worker's own terminal delivery afterwards is idempotent.
      // Dropped if the user switched workspace meanwhile, like the
      // other card updates above.
      if (workspaceIdRef.current !== ws) return;
      const message =
        typeof outcome?.message === "string" && outcome.message
          ? outcome.message
          : "That generation was cancelled, so nothing from it will appear later.";
      dispatch({
        type: "delivery",
        event: { conversationId: ws ?? "", jobId, kind: { kind: "error", message } },
      });
      dispatchPodium({ type: "failed", jobId });
    } catch (error) {
      if (workspaceIdRef.current !== ws) return;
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

  // --- Attach / import a reference picture ---------------------------

  const onImportedCard = useCallback(
    (workspaceId: string, cardId: string, versionId: string) => {
      // The card belongs to the workspace the import started in,
      // even if the user has since switched elsewhere: it is
      // delivered to that workspace (applyDelivery drops it here
      // while it is off-screen) and never opened in the workspace
      // that happens to be selected now.
      applyDelivery({
        conversationId: workspaceId,
        cardId,
        kind: { kind: "cardMoved", versionId },
      });
      if (workspaceIdRef.current !== workspaceId) return;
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
        if (card.versionId) onImportedCard(ws, card.id, card.versionId);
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
      // Refuse oversized files before reading/encoding them whole
      // (the core enforces the same 25 MB bound again).
      if (file.size > 25 * 1024 * 1024) {
        dispatch({
          type: "notice_added",
          id: `attach-err-${Date.now()}`,
          text: "That picture is too large. Choose one under 25 MB.",
          settingsAction: true,
        });
        return;
      }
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
        if (card.versionId) onImportedCard(ws, card.id, card.versionId);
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
      stashCurrentDraft();
      setAtHome(false);
      applyWorkspaceId(item.workspaceId);
      setScreen("chat");
      setPodiumFull(false);
      try {
        const fresh = await refreshAssets(item.workspaceId);
        await loadConversation(item.workspaceId);
        if (workspaceIdRef.current === item.workspaceId) restoreDraft(item.workspaceId);
        const version = fresh
          .flatMap((b) => b.versions)
          .find((v) => v.id === item.versionId);
        if (version) viewVersion(version);
      } catch (error) {
        setAnnounce(`That model couldn't be opened: ${String(error)}`);
      }
    },
    [refreshAssets, loadConversation, viewVersion, stashCurrentDraft, restoreDraft],
  );

  const openGalleryImage = useCallback(
    async (item: GalleryImageItem) => {
      stashCurrentDraft();
      setAtHome(false);
      applyWorkspaceId(item.workspaceId);
      setScreen("chat");
      setPendingCardVersionId(item.versionId);
      try {
        await refreshAssets(item.workspaceId);
        await loadConversation(item.workspaceId);
        if (workspaceIdRef.current === item.workspaceId) restoreDraft(item.workspaceId);
      } catch (error) {
        setAnnounce(`That picture couldn't be opened: ${String(error)}`);
      }
    },
    [refreshAssets, loadConversation, stashCurrentDraft, restoreDraft],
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

  // The sidebar Home tab is the home surface (new chat, unsent).
  const goChat = useCallback(() => {
    goHome();
  }, [goHome]);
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
  // Emits a breadcrumb for every sampling interval (the viewer
  // calls this twice a second): a same-value React state update
  // would bail out and skip the effect below, so stable FPS still
  // records a sample each interval.
  const handleFps = useCallback((n: number) => {
    setFps(n);
    if (!showHudRef.current || !isTauri()) return;
    const tri = trianglesRef.current;
    if (tri == null) return;
    void invoke("spike_measure", {
      label: "viewer_fps",
      value: n,
      triangles: tri,
    }).catch(() => {});
  }, []);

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
      onChange={onDraftChange}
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
      onChange={onDraftChange}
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
      topRow={<ComposerContextRow connected={chatProfile !== null} />}
      focusNonce={composerFocusNonce}
    />
  );

  const connectCard = (
    <div className="connect-card">
      <div className="connect-card-text">
        <p className="connect-card-title">Molly needs a chat model before she can talk</p>
        <p className="connect-card-body">
          Connect a vision-capable chat model in Settings → Models and she'll be right here.
          Picture and 3D services are only needed when you want to make something. Anything
          you type is kept while you set up.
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

  // Only chats that have started (at least one message) are
  // listed; the currently open one always shows while it goes.
  const visibleWorkspaces = workspaces.filter(
    (w) => (w.messageCount ?? 1) > 0 || w.id === workspaceId,
  );

  const sidebar = (
    <Sidebar
      screen={sidebarScreen}
      workspaces={visibleWorkspaces}
      currentId={atHome ? null : workspaceId}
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
      <main className="main-panel" aria-label="Settings">
        {settingsTab === "models" ? (
          <ModelsSettings
            onOpenAppearance={() => setSettingsTab("appearance")}
            onChanged={() => void loadProfiles()}
            focusRequest={settingsFocus}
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
                {chatProfile ? (
                  <>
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
                              onDraftChange(chip);
                              setComposerFocusNonce((n) => n + 1);
                            }}
                          >
                            {chip}
                          </button>
                        ))}
                      </div>
                    </div>
                    <div className="opening-composer">{mainComposer}</div>
                  </>
                ) : (
                  // No model connected yet: nothing else on this
                  // surface — just the connect card, centred.
                  <div className="opening-center opening-center-connect">
                    {connectCard}
                  </div>
                )}
              </div>
            ) : (
              <>
                <Conversation
                  items={chatState.items}
                  briefConfirmed={briefConfirmed}
                  confirmPending={confirmPending}
                  onSaveBrief={(brief) => saveBriefForm(brief)}
                  onConfirmBrief={(brief) => void confirmMake(brief)}
                  onReferenceBrief={(brief) => void createReference(brief)}
                  onOpenImageCard={setSelectedCardId}
                  onApproveImage={(versionId) => void approvePicture(versionId)}
                  onCancelJob={(jobId) => void cancelJob(jobId)}
                  onViewVersion={(versionId) => void viewVersionById(versionId)}
                  onExportVersion={(versionId) => void exportFromChat(versionId)}
                  exportPending={busy}
                  onOpenSettings={goSettings}
                  thinking={chatState.replyStreaming && chatState.activeReplyId === null}
                />
                <div className="conversation-composer">{chatComposer}</div>
              </>
            )}
          </main>
        ) : null}
        {podiumOpen ? (
          <>
            {!podiumFull ? (
              <ResizeHandle
                label="Resize podium"
                value={panelWidths.podium}
                min={PODIUM_WIDTH_MIN}
                max={PODIUM_WIDTH_MAX}
                defaultWidth={PODIUM_WIDTH_DEFAULT}
                direction={-1}
                onChange={(podium) =>
                  setPanelWidths((prev) => ({
                    ...prev,
                    podium: limitWithinChat(".podium", podium, prev.podium, PODIUM_WIDTH_MIN),
                  }))
                }
              />
            ) : null}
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
          </>
        ) : null}
      </>
    );
  }

  return (
    <div
      className={[
        "app-shell",
        podiumFull ? "podium-full" : "",
        // The podium is beside the chat: the sidebar's width cap
        // keeps room for it only then (see .podium-visible).
        screen === "chat" && podiumOpen && !podiumFull ? "podium-visible" : "",
      ]
        .filter(Boolean)
        .join(" ")}
      style={
        {
          "--sidebar-w": `${panelWidths.sidebar}px`,
          "--podium-w": `${panelWidths.podium}px`,
        } as CSSProperties
      }
    >
      {sidebar}
      {!sidebarCollapsed ? (
        <ResizeHandle
          label="Resize sidebar"
          value={panelWidths.sidebar}
          min={SIDEBAR_WIDTH_MIN}
          max={SIDEBAR_WIDTH_MAX}
          defaultWidth={SIDEBAR_WIDTH_DEFAULT}
          direction={1}
          onChange={(sidebar) =>
            setPanelWidths((prev) => ({
              ...prev,
              sidebar: limitWithinChat(".sidebar", sidebar, prev.sidebar, SIDEBAR_WIDTH_MIN),
            }))
          }
        />
      ) : null}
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

/** Keep a dragged panel from squeezing the chat panel below its
 *  minimum, measured from the rendered layout. With no chat panel
 *  on screen (settings, gallery) the request passes through. */
function limitWithinChat(
  panelSelector: string,
  requested: number,
  stored: number,
  min: number,
): number {
  const chat = document.querySelector<HTMLElement>(".main-panel");
  const panel = document.querySelector<HTMLElement>(panelSelector);
  if (!chat || !panel) return requested;
  // The stored width can be larger than what is shown when the
  // window is small; growth is measured from the rendered width.
  const current = Math.min(stored, panel.getBoundingClientRect().width);
  return limitToChatRoom(requested, current, chat.getBoundingClientRect().width, min);
}

function convertFileSrcSafe(path: string): string {
  try {
    return convertFileSrc(path);
  } catch {
    return "";
  }
}
