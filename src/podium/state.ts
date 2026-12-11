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
}

export const initialPodiumState: PodiumState = {
  open: false,
  selectedVersionId: null,
  selectedAssetId: null,
  runningJobIds: [],
};

export interface LoadedVersionRef {
  versionId: string;
  assetId: string;
  versionNumber: number;
  createdAtMs: number;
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
  | { type: "assets_loaded"; versions: LoadedVersionRef[] }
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
        return { ...state, selectedAssetId: current.assetId, open: true };
      }
      // No (or stale) selection: fall back to the newest version so
      // a reopened workspace shows its latest asset selected, with
      // the podium open on it.
      const latest = [...action.versions].sort(
        (a, b) =>
          b.createdAtMs - a.createdAtMs || b.versionNumber - a.versionNumber,
      )[0];
      return {
        ...state,
        selectedVersionId: latest.versionId,
        selectedAssetId: latest.assetId,
        open: true,
      };
    }
    case "job_started":
      return { ...state, runningJobIds: withRunning(state, action.jobId) };
    case "progress":
      // Progress only marks the job running. It never touches
      // `open`, so it can never reopen a collapsed podium.
      return action.jobId
        ? { ...state, runningJobIds: withRunning(state, action.jobId) }
        : state;
    case "completed":
      return {
        ...state,
        runningJobIds: withoutRunning(state, action.jobId),
        selectedVersionId: action.versionId ?? state.selectedVersionId,
        selectedAssetId: action.assetId ?? state.selectedAssetId,
        open: action.opensPodium ? true : state.open,
      };
    case "failed":
      return { ...state, runningJobIds: withoutRunning(state, action.jobId) };
    case "reset_running":
      return { ...state, runningJobIds: [] };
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
