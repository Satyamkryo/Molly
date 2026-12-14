import { describe, expect, it } from "vitest";
import {
  initialPodiumState,
  podiumActionForDelivery,
  podiumFpsCap,
  podiumReducer,
  podiumShouldRender,
  type PodiumState,
} from "./state";
import type { DeliveryEvent } from "../chat/reducer";

const v1 = { versionId: "v1", assetId: "a1", versionNumber: 1, createdAtMs: 100 };
const v2 = { versionId: "v2", assetId: "a1", versionNumber: 2, createdAtMs: 200 };

function delivery(kind: DeliveryEvent["kind"], jobId?: string): DeliveryEvent {
  return { conversationId: "ws-1", jobId, kind };
}

describe("podium auto-open", () => {
  it("opens on a delivered completion with the selected asset", () => {
    const action = podiumActionForDelivery(
      delivery({ kind: "completed", versionId: "v2", opensPodium: true }, "job-1"),
    );
    expect(action).not.toBeNull();
    const next = podiumReducer(initialPodiumState, action!);
    expect(next.open).toBe(true);
    expect(next.selectedVersionId).toBe("v2");
  });

  it("does not open when the delivery says not to", () => {
    const next = podiumReducer(initialPodiumState, {
      type: "completed",
      versionId: "v2",
      opensPodium: false,
    });
    expect(next.open).toBe(false);
    expect(next.selectedVersionId).toBe("v2");
  });

  it("progress never reopens a collapsed podium", () => {
    const collapsed: PodiumState = { ...initialPodiumState, open: false };
    const afterProgress = podiumReducer(collapsed, { type: "progress", jobId: "j1" });
    expect(afterProgress.open).toBe(false);
    const afterStart = podiumReducer(afterProgress, {
      type: "job_started",
      jobId: "j2",
    });
    expect(afterStart.open).toBe(false);

    const action = podiumActionForDelivery(
      delivery({ kind: "progress", stage: "Working", percent: 40 }, "j3"),
    );
    expect(podiumReducer(collapsed, action!).open).toBe(false);
  });

  it("progress does not collapse an open podium either", () => {
    const open: PodiumState = { ...initialPodiumState, open: true };
    const next = podiumReducer(open, { type: "progress", jobId: "j1" });
    expect(next.open).toBe(true);
  });
});

describe("collapse and rendering", () => {
  it("toggle collapses and reopens without losing the selection", () => {
    let state = podiumReducer(initialPodiumState, {
      type: "select_version",
      versionId: "v1",
      assetId: "a1",
      open: true,
    });
    expect(podiumShouldRender(state)).toBe(true);
    state = podiumReducer(state, { type: "toggle_open" });
    expect(state.open).toBe(false);
    expect(podiumShouldRender(state)).toBe(false);
    expect(state.selectedVersionId).toBe("v1");
    state = podiumReducer(state, { type: "toggle_open" });
    expect(state.open).toBe(true);
  });
});

describe("30 fps cap while a generation runs", () => {
  it("caps only while a job is running", () => {
    expect(podiumFpsCap(initialPodiumState)).toBe(0);
    let state = podiumReducer(initialPodiumState, {
      type: "job_started",
      jobId: "job-1",
    });
    expect(podiumFpsCap(state)).toBe(30);
    state = podiumReducer(state, { type: "progress", jobId: "job-1" });
    expect(podiumFpsCap(state)).toBe(30);
    state = podiumReducer(state, { type: "progress", jobId: "job-2" });
    expect(state.runningJobIds).toHaveLength(2);
    state = podiumReducer(state, {
      type: "completed",
      jobId: "job-1",
      versionId: "v1",
      opensPodium: true,
    });
    expect(podiumFpsCap(state)).toBe(30);
    state = podiumReducer(state, { type: "failed", jobId: "job-2" });
    expect(podiumFpsCap(state)).toBe(0);
  });

  it("a finished job is never resurrected by a stale snapshot, in either order", () => {
    // Completed first, then the stale running snapshot arrives.
    let state = podiumReducer(initialPodiumState, {
      type: "completed",
      jobId: "job-1",
      versionId: "v2",
      opensPodium: true,
    });
    state = podiumReducer(state, { type: "job_started", jobId: "job-1" });
    expect(state.runningJobIds).toEqual([]);
    state = podiumReducer(state, { type: "progress", jobId: "job-1" });
    expect(state.runningJobIds).toEqual([]);

    // Snapshot first, then completion: removed and remembered.
    let other = podiumReducer(initialPodiumState, { type: "job_started", jobId: "job-9" });
    expect(other.runningJobIds).toEqual(["job-9"]);
    other = podiumReducer(other, {
      type: "completed",
      jobId: "job-9",
      versionId: "v1",
      opensPodium: true,
    });
    expect(other.runningJobIds).toEqual([]);
    other = podiumReducer(other, { type: "job_started", jobId: "job-9" });
    expect(other.runningJobIds).toEqual([]);

    // Failed jobs are terminal too.
    let failed = podiumReducer(initialPodiumState, { type: "job_started", jobId: "job-2" });
    failed = podiumReducer(failed, { type: "failed", jobId: "job-2" });
    failed = podiumReducer(failed, { type: "job_started", jobId: "job-2" });
    expect(failed.runningJobIds).toEqual([]);
  });

  it("completion without a resolved asset does not retain another version's asset", () => {
    const state: PodiumState = {
      ...initialPodiumState,
      selectedVersionId: "v1",
      selectedAssetId: "asset-of-v1",
    };
    const next = podiumReducer(state, {
      type: "completed",
      jobId: "job-1",
      versionId: "v2",
      opensPodium: true,
    });
    expect(next.selectedVersionId).toBe("v2");
    expect(next.selectedAssetId).toBeNull();
    // Same-version completion keeps the paired asset.
    const same = podiumReducer(state, {
      type: "completed",
      jobId: "job-1",
      versionId: "v1",
      opensPodium: true,
    });
    expect(same.selectedAssetId).toBe("asset-of-v1");
  });

  it("duplicate progress for one job does not double-count", () => {
    let state = podiumReducer(initialPodiumState, { type: "progress", jobId: "j" });
    state = podiumReducer(state, { type: "progress", jobId: "j" });
    expect(state.runningJobIds).toEqual(["j"]);
  });
});

describe("version selection", () => {
  it("selecting a version updates the selection and can open", () => {
    const next = podiumReducer(initialPodiumState, {
      type: "select_version",
      versionId: "v2",
      assetId: "a1",
      open: true,
    });
    expect(next.selectedVersionId).toBe("v2");
    expect(next.selectedAssetId).toBe("a1");
    expect(next.open).toBe(true);
  });

  it("assets_loaded picks the newest version when nothing is selected", () => {
    const next = podiumReducer(initialPodiumState, {
      type: "assets_loaded",
      versions: [v1, v2],
    });
    expect(next.selectedVersionId).toBe("v2");
    expect(next.selectedAssetId).toBe("a1");
    // A loaded workspace with assets opens the podium on its
    // selected version, so prior work is immediately readable.
    expect(next.open).toBe(true);
  });

  it("assets_loaded prefers the delivered version over later candidates", () => {
    // v1 was delivered; v2 is a later rejected attempt and v3 a
    // cancelled run's candidate. The fallback must land on v1.
    const next = podiumReducer(initialPodiumState, {
      type: "assets_loaded",
      versions: [
        { ...v1, delivered: true },
        v2,
        { versionId: "v3", assetId: "a1", versionNumber: 3, createdAtMs: 300 },
      ],
    });
    expect(next.selectedVersionId).toBe("v1");
  });

  it("assets_loaded with no versions clears the selection", () => {
    const state: PodiumState = {
      ...initialPodiumState,
      selectedVersionId: "v1",
      selectedAssetId: "a1",
      open: true,
    };
    const next = podiumReducer(state, { type: "assets_loaded", versions: [] });
    expect(next.selectedVersionId).toBeNull();
    expect(next.selectedAssetId).toBeNull();
  });

  it("assets_loaded keeps a still-valid selection", () => {
    const state: PodiumState = {
      ...initialPodiumState,
      selectedVersionId: "v1",
      selectedAssetId: "stale",
    };
    const next = podiumReducer(state, { type: "assets_loaded", versions: [v1, v2] });
    expect(next.selectedVersionId).toBe("v1");
    expect(next.selectedAssetId).toBe("a1");
  });

  it("a background assets refresh never reopens a collapsed podium", () => {
    const collapsed: PodiumState = {
      ...initialPodiumState,
      open: false,
      selectedVersionId: "v1",
      selectedAssetId: "a1",
    };
    const kept = podiumReducer(collapsed, {
      type: "assets_loaded",
      versions: [v1, v2],
      keepOpen: true,
    });
    expect(kept.open).toBe(false);
    const fresh = podiumReducer(
      { ...initialPodiumState, open: false },
      { type: "assets_loaded", versions: [v1, v2], keepOpen: true },
    );
    expect(fresh.open).toBe(false);
    expect(fresh.selectedVersionId).not.toBeNull();
    // A workspace load still opens it.
    expect(podiumReducer(collapsed, { type: "assets_loaded", versions: [v1, v2] }).open).toBe(
      true,
    );
  });

  it("assets_loaded falls back when the selection went stale", () => {
    const state: PodiumState = {
      ...initialPodiumState,
      selectedVersionId: "gone",
      selectedAssetId: "a1",
    };
    const next = podiumReducer(state, { type: "assets_loaded", versions: [v1, v2] });
    expect(next.selectedVersionId).toBe("v2");
  });
});

describe("podium toggle", () => {
  it("toggles open and closed, and set_open is explicit", () => {
    let state = podiumReducer(initialPodiumState, { type: "toggle_open" });
    expect(state.open).toBe(true);
    expect(podiumShouldRender(state)).toBe(true);
    state = podiumReducer(state, { type: "toggle_open" });
    expect(state.open).toBe(false);
    expect(podiumShouldRender(state)).toBe(false);
    state = podiumReducer(state, { type: "set_open", open: true });
    expect(state.open).toBe(true);
    state = podiumReducer(state, { type: "set_open", open: true });
    expect(state.open).toBe(true);
  });
});

describe("workspace switching", () => {
  it("reset_running forgets the previous workspace's jobs", () => {
    let state = podiumReducer(initialPodiumState, { type: "job_started", jobId: "old" });
    expect(podiumFpsCap(state)).toBe(30);
    state = podiumReducer(state, { type: "reset_running" });
    expect(state.runningJobIds).toEqual([]);
    expect(podiumFpsCap(state)).toBe(0);
  });
});

describe("delivery mapping", () => {
  it("ignores image-card events for podium purposes", () => {
    expect(
      podiumActionForDelivery(delivery({ kind: "cardStarted", stage: "Drawing" }, undefined)),
    ).toBeNull();
    expect(
      podiumActionForDelivery(delivery({ kind: "notice", message: "hi" })),
    ).toBeNull();
  });
});
