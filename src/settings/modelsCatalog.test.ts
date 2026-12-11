import { describe, expect, it } from "vitest";
import {
  buildModelOptions,
  cardStateFromProfile,
  catalogHasUnreported,
  catalogKeyFor,
  chatCatalogMessage,
  connectionTestStatus,
  fetchedCatalogStatus,
  hydrateCardState,
  profileIdForForm,
  resolvePickerValue,
  transientCatalogKey,
  UNREPORTED_VISION_NOTE,
  upsertProfile,
  type CatalogModel,
  type ConnectionTestResult,
  type ProfileDto,
} from "./modelsCatalog";

function profile(overrides: Partial<ProfileDto> = {}): ProfileDto {
  return {
    id: "profile-1",
    label: "Meta",
    kind: "chat",
    baseUrl: "https://api.example.invalid/v1",
    modelId: null,
    adapter: "protocol",
    optionsJson: "{}",
    hasKey: true,
    createdAtMs: 1,
    updatedAtMs: 2,
    ...overrides,
  };
}

function model(modelId: string, source: string, visionCapable = false): CatalogModel {
  return { profileId: "profile-1", modelId, visionCapable, source };
}

describe("Bug 1: the typed provider label persists and never duplicates", () => {
  it("save with label Meta, reload settings: the field still shows Meta", () => {
    // The card remounted right after saving, before the refreshed
    // profile list arrived, so it started blank; hydration from
    // the saved profile then fills the field exactly as saved.
    const blank = cardStateFromProfile("chat", null);
    expect(blank.label).toBe("");
    const saved = profile({ label: "Meta" });
    const { state, hydratedId } = hydrateCardState("chat", saved, null, blank);
    expect(hydratedId).toBe(saved.id);
    expect(state.label).toBe("Meta");
    expect(state.baseUrl).toBe(saved.baseUrl);
    // And a fresh mount from the reloaded profile agrees.
    expect(cardStateFromProfile("chat", saved).label).toBe("Meta");
  });

  it("editing and saving again keeps exactly one profile", () => {
    const saved = profile({ label: "Meta" });
    const first = upsertProfile([], saved);
    expect(first).toHaveLength(1);
    expect(first[0].label).toBe("Meta");
    // The form saves against the same profile id…
    expect(profileIdForForm(saved)).toBe(saved.id);
    const edited: ProfileDto = { ...saved, label: "Meta main", updatedAtMs: 3 };
    const second = upsertProfile(first, edited);
    expect(second).toHaveLength(1);
    expect(second[0].id).toBe(saved.id);
    expect(second[0].label).toBe("Meta main");
  });

  it("hydration for the same profile never clobbers typing in progress", () => {
    const saved = profile();
    const typing = { ...cardStateFromProfile("chat", saved), label: "Meta typ" };
    const { state } = hydrateCardState("chat", saved, saved.id, typing);
    expect(state.label).toBe("Meta typ");
  });

  it("switching back to a new connection clears the hydrated identity", () => {
    const saved = profile();
    const typing = cardStateFromProfile("chat", saved);
    const { state, hydratedId } = hydrateCardState("chat", null, saved.id, typing);
    expect(hydratedId).toBeNull();
    expect(state.label).toBe("");
    expect(state.modelId).toBe("");
  });
});

describe("Bug 2: unfiltered fallback counts and note agree with the picker", () => {
  const unfiltered: CatalogModel[] = [
    model("muse-ember-1.1", "unreported"),
    model("muse-spark-1.3", "unreported"),
    model("muse-wonder-1.0", "unreported"),
  ];

  it("shows the plain note and never claims a picture-capable count", () => {
    expect(catalogHasUnreported(unfiltered)).toBe(true);
    const message = chatCatalogMessage({
      listedCount: 11,
      models: unfiltered,
      unfiltered: true,
    });
    expect(message).toContain("listed 11 model(s), 3 of them look like chat models");
    expect(message).toContain(UNREPORTED_VISION_NOTE);
    expect(message).not.toContain("can see pictures — pick");
    const testStatus = connectionTestStatus(
      {
        ok: true,
        message: "Connected. Molly can see 11 model(s) there.",
        models: unfiltered,
        listedCount: 11,
        unfiltered: true,
      },
      "chat",
    );
    expect(testStatus).not.toContain("Molly can see 11");
    expect(testStatus).toContain(UNREPORTED_VISION_NOTE);
  });

  it("filtered lists report listed vs picture-capable from the same result", () => {
    const filtered = [model("vision-a", "provider", true), model("gpt-4o", "builtin", true)];
    const status = connectionTestStatus(
      {
        ok: true,
        message: "Connected. Molly can see 3 model(s) there.",
        models: filtered,
        listedCount: 3,
        unfiltered: false,
      },
      "chat",
    );
    expect(status).toContain("listed 3 model(s), 2 can see pictures");
    expect(status).not.toContain("Molly can see 3");
    expect(catalogHasUnreported(filtered)).toBe(false);
    expect(fetchedCatalogStatus("chat", filtered)).toBe(
      "Molly found 2 model(s) that can see pictures — pick one above, then Save.",
    );
    expect(fetchedCatalogStatus("chat", unfiltered)).toContain(UNREPORTED_VISION_NOTE);
    expect(fetchedCatalogStatus("chat", [])).toContain("no picture-capable models");
  });
});

describe("Bug 3: picker contents after Test connection", () => {
  it("fills options from the test result and keeps a saved choice selected", () => {
    const result: ConnectionTestResult = {
      ok: true,
      message: "Connected.",
      models: [
        model("muse-ember-1.1", "unreported"),
        model("muse-spark-1.3", "unreported"),
      ],
      listedCount: 2,
      unfiltered: true,
    };
    const catalog = result.models;
    // No choice yet: nothing is auto-selected.
    expect(resolvePickerValue("", catalog)).toBe("");
    expect(buildModelOptions("", catalog).map((m) => m.modelId)).toEqual([
      "muse-ember-1.1",
      "muse-spark-1.3",
    ]);
    // A previously saved model that is still listed stays selected.
    expect(resolvePickerValue("muse-spark-1.3", catalog)).toBe("muse-spark-1.3");
    const options = buildModelOptions("muse-spark-1.3", catalog);
    expect(options[0].modelId).toBe("muse-spark-1.3");
    expect(options).toHaveLength(2);
    // An in-progress choice not in the fresh list still shows.
    expect(buildModelOptions("typed-by-hand", catalog).map((m) => m.modelId)).toContain(
      "typed-by-hand",
    );
  });

  it("generation test status rebuilds its count from the returned list", () => {
    const status = connectionTestStatus(
      {
        ok: true,
        message: "Connected. That service takes a written description. Molly found 99 model(s) there — pick one above, then Save.",
        models: [model("picture-model-a", "provider"), model("picture-model-b", "provider")],
        listedCount: 2,
        unfiltered: false,
      },
      "generation",
      "protocol",
    );
    expect(status).toContain("found 2 model(s)");
    expect(status).not.toContain("99");
  });

  it("every provider shape leaves options whose count matches the status", () => {
    const shapes: { models: CatalogModel[]; listedCount: number; unfiltered: boolean }[] = [
      // String-array modalities, filtered.
      { models: [model("vision-a", "provider", true)], listedCount: 2, unfiltered: false },
      // Object modalities / capabilities, filtered.
      { models: [model("vision-a", "provider", true), model("gpt-4o", "builtin", true)], listedCount: 3, unfiltered: false },
      // No modality info at all: unfiltered fallback.
      { models: [model("chat-a", "unreported"), model("chat-b", "unreported")], listedCount: 2, unfiltered: true },
      // Mixed explicit text-only + unknown known-list hit.
      { models: [model("muse-ember-1.1", "builtin", true)], listedCount: 3, unfiltered: false },
    ];
    for (const shape of shapes) {
      const options = buildModelOptions("", shape.models);
      expect(options.length).toBeGreaterThan(0);
      const status = connectionTestStatus(
        { ok: true, message: "Connected.", models: shape.models, listedCount: shape.listedCount, unfiltered: shape.unfiltered },
        "chat",
      );
      // The count the status claims for the picker is the picker size.
      if (shape.unfiltered) {
        expect(status).toContain(`listed ${shape.listedCount} model(s)`);
        expect(status).toContain(UNREPORTED_VISION_NOTE);
      } else {
        expect(status).toContain(`${shape.models.length} can see pictures`);
      }
      expect(options.map((o) => o.modelId)).toEqual(shape.models.map((m) => m.modelId));
    }
  });

  it("unsaved forms use a per-slot transient catalog key", () => {
    expect(transientCatalogKey("chat")).toBe("new:chat");
    expect(catalogKeyFor(null, "chat")).toBe("new:chat");
    expect(catalogKeyFor("", "image")).toBe("new:image");
    expect(catalogKeyFor("profile-9", "chat")).toBe("profile-9");
  });
});
