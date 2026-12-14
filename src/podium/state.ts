/**
 * Pure podium state logic (Milestone 5).
 *
 * The podium is the right-hand viewer panel. Its rules come from
 * the spec: it opens automatically when a finished model is
 * delivered (and when a workspace with assets is loaded, so a
 * reopened workspace shows its selected asset), ordinary progress
 * updates never reopen it once the user has collapsed it,
 * collapsing stops all drawing (the panel unmounts the viewer),
 * and while a generation job runs the viewer is capped at 30 fps.
 * Version selection is explicit user state here so the chat panel,
 * the podium version list and the asset list always agree on what
 * is selected.
 */

import type { DeliveryEvent } from "../chat/reducer";

export interface PodiumState {
  open: boolean;
  selectedVersionId: string | null;
  selectedAssetId: string | null;
  /** 3D generation jobs currently running (for the fps cap). */
  runningJobIds: string[];
  /** Jobs already completed/failed here: a stale running snapshot
   * or late progress for one of these must never resurrect it. */
  finishedJobIds?: string[];
}

export const initialPodiumState: PodiumState = {
  open: false,
  selectedVersionId: null,
  selectedAssetId: null,
  runningJobIds: [],
  finishedJobIds: [],
};

export interface LoadedVersionRef {
  versionId: string;
  assetId: string;
  versionNumber: number;
  createdAtMs: number;
  /** A completed job delivered this version (the persisted
   * default). Absent/false for candidate versions of runs that
   * never delivered them (still running, failed, cancelled, or
   * later attempts a completed run did not pick). */
  delivered?: boolean;
}

export type PodiumAction =
  | { type: "toggle_open" }
  | { type: "set_open"; open: boolean }
  | {
      type: "select_version";
      versionId: string;
      assetId: string;
      /** Explicit user selection may also open the panel. */
      open?: boolean;
    }
  | {
      type: "assets_loaded";
      versions: LoadedVersionRef[];
      /** Background refresh: keep the podium open or collapsed as
       *  the user left it (workspace loads and deliveries open it). */
      keepOpen?: boolean;
    }
  | { type: "job_started"; jobId: string }
  | { type: "progress"; jobId?: string }
  | {
      type: "completed";
      jobId?: string;
      versionId?: string | null;
      assetId?: string | null;
      opensPodium: boolean;
    }
  | { type: "failed"; jobId?: string }
  /** A different workspace was loaded: its running jobs are
   * reconstructed from the store, so forget the previous one's. */
  | { type: "reset_running" };

/** Frame-rate cap for the viewer: 30 while a generation runs. */
export function podiumFpsCap(state: PodiumState): number {
  return state.runningJobIds.length > 0 ? 30 : 0;
}

/** The viewer only draws while the podium is open. */
export function podiumShouldRender(state: PodiumState): boolean {
  return state.open;
}

function withRunning(state: PodiumState, jobId: string): string[] {
  return state.runningJobIds.includes(jobId)
    ? state.runningJobIds
    : [...state.runningJobIds, jobId];
}

function withoutRunning(state: PodiumState, jobId?: string): string[] {
  if (!jobId) return state.runningJobIds;
  return state.runningJobIds.filter((id) => id !== jobId);
}

function withFinished(state: PodiumState, jobId?: string): string[] {
  const finished = state.finishedJobIds ?? [];
  if (!jobId || finished.includes(jobId)) return finished;
  return [...finished, jobId];
}

function isFinished(state: PodiumState, jobId?: string): boolean {
  return !!jobId && (state.finishedJobIds ?? []).includes(jobId);
}

export function podiumReducer(
  state: PodiumState,
  action: PodiumAction,
): PodiumState {
  switch (action.type) {
    case "toggle_open":
      return { ...state, open: !state.open };
    case "set_open":
      return { ...state, open: action.open };
    case "select_version":
      return {
        ...state,
        selectedVersionId: action.versionId,
        selectedAssetId: action.assetId,
        open: action.open ?? state.open,
      };
    case "assets_loaded": {
      if (action.versions.length === 0) {
        return { ...state, selectedVersionId: null, selectedAssetId: null };
      }
      const current = action.versions.find(
        (v) => v.versionId === state.selectedVersionId,
      );
      if (current) {
        // Keep the user's selection; just resync its asset. The
        // podium opens so a loaded workspace shows its asset.
        return {
          ...state,
          selectedAssetId: current.assetId,
          open: action.keepOpen ? state.open : true,
        };
      }
      // No (or stale) selection: fall back to the newest delivered
      // version when one exists, so a reopened workspace shows the
      // version the last completed run actually delivered — never
      // a later rejected attempt (or a cancelled run's candidate)
      // that merely sits later in history. Only when nothing was
      // ever delivered does the newest version overall show.
      const delivered = action.versions.filter((v) => v.delivered);
      const pool = delivered.length > 0 ? delivered : action.versions;
      const latest = [...pool].sort(
        (a, b) =>
          b.createdAtMs - a.createdAtMs || b.versionNumber - a.versionNumber,
      )[0];
      return {
        ...state,
        selectedVersionId: latest.versionId,
        selectedAssetId: latest.assetId,
        open: action.keepOpen ? state.open : true,
      };
    }
    case "job_started":
      // A stale running snapshot landing after completion must
      // not resurrect the finished job (either event order).
      if (isFinished(state, action.jobId)) return state;
      return { ...state, runningJobIds: withRunning(state, action.jobId) };
    case "progress":
      // Progress only marks the job running. It never touches
      // `open`, so it can never reopen a collapsed podium.
      if (!action.jobId || isFinished(state, action.jobId)) return state;
      return { ...state, runningJobIds: withRunning(state, action.jobId) };
    case "completed":
      return {
        ...state,
        runningJobIds: withoutRunning(state, action.jobId),
        finishedJobIds: withFinished(state, action.jobId),
        selectedVersionId: action.versionId ?? state.selectedVersionId,
        // Never retain an asset id belonging to another version:
        // a new delivered version without its asset resolved
        // clears the stale pairing (the refreshed bundles that
        // precede this event normally supply the asset).
        selectedAssetId:
          action.assetId ??
          (action.versionId && action.versionId !== state.selectedVersionId
            ? null
            : state.selectedAssetId),
        open: action.opensPodium ? true : state.open,
      };
    case "failed":
      return {
        ...state,
        runningJobIds: withoutRunning(state, action.jobId),
        finishedJobIds: withFinished(state, action.jobId),
      };
    case "reset_running":
      return { ...state, runningJobIds: [], finishedJobIds: [] };
    default:
      return state;
  }
}

/** Maps a core delivery event onto a podium action, if it has one. */
export function podiumActionForDelivery(
  event: DeliveryEvent,
): PodiumAction | null {
  const kind = event.kind;
  switch (kind.kind) {
    case "jobStarted":
      return event.jobId ? { type: "job_started", jobId: event.jobId } : null;
    case "progress":
      return { type: "progress", jobId: event.jobId };
    case "completed":
      return {
        type: "completed",
        jobId: event.jobId,
        versionId: kind.versionId ?? null,
        opensPodium: kind.opensPodium,
      };
    case "error":
      return { type: "failed", jobId: event.jobId };
    default:
      return null;
  }
}
