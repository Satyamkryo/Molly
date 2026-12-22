import { describe, expect, it } from "vitest";
import {
  buildModelOptions,
  candidatesForSlot,
  cardStateFromProfile,
  catalogHasUnreported,
  catalogKeyFor,
  catalogNoteFor,
  chatCatalogMessage,
  connectionTestStatus,
  defaultSlotIds,
  fetchedCatalogStatus,
  generationCatalogMessage,
  hydrateCardState,
  nextSlotIds,
  profileBelongsToSlot,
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
    expect(message).toBe("Listed 11; 3 look like chat models.");
    // The plain note lives under the picker, not in the status line.
    expect(catalogNoteFor("chat", unfiltered)).toBe(UNREPORTED_VISION_NOTE);
    const testStatus = connectionTestStatus(
      {
        ok: true,
        message: "Connected. Molly can see 11 model(s) there.",
        models: unfiltered,
        allModels: unfiltered,
        listedCount: 11,
        unfiltered: true,
      },
      "chat",
    );
    expect(testStatus).toBe("Connected. Listed 11; 3 look like chat models.");
  });

  it("filtered lists report listed vs picture-capable from the same result", () => {
    const filtered = [model("vision-a", "provider", true), model("gpt-4o", "builtin", true)];
    const status = connectionTestStatus(
      {
        ok: true,
        message: "Connected. Molly can see 3 model(s) there.",
        models: filtered,
        allModels: filtered,
        listedCount: 3,
        unfiltered: false,
      },
      "chat",
    );
    expect(status).toBe("Connected. Listed 3; 2 support image input.");
    expect(catalogHasUnreported(filtered)).toBe(false);
    expect(fetchedCatalogStatus("chat", filtered)).toBe("2 support image input.");
    expect(fetchedCatalogStatus("chat", unfiltered)).toBe("3 models listed.");
    expect(fetchedCatalogStatus("chat", [])).toBe("That service listed no models.");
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
      allModels: [],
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
        allModels: [],
        listedCount: 2,
        unfiltered: false,
      },
      "image",
      "protocol",
    );
    expect(status).toBe("Connected. 2 image models.");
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
        { ok: true, message: "Connected.", models: shape.models, allModels: [], listedCount: shape.listedCount, unfiltered: shape.unfiltered },
        "chat",
      );
      // The count the status claims for the picker is the picker size.
      if (shape.unfiltered) {
        expect(status).toBe(`Connected. ${shape.listedCount} models listed.`);
        expect(catalogNoteFor("chat", shape.models)).toBe(UNREPORTED_VISION_NOTE);
      } else {
        expect(status).toContain(`${shape.models.length} support image input`);
      }
      expect(options.map((o) => o.modelId)).toEqual(shape.models.map((m) => m.modelId));
    }
  });

  it("per-card isolation: each card lists and defaults only its own profiles", () => {
    const gen = (id: string, role?: string): ProfileDto =>
      profile({
        id,
        kind: "generation",
        optionsJson: role ? JSON.stringify({ role }) : "{}",
      });
    const chatP = profile({ id: "chat-1" });
    const imageP = gen("img-1", "image");
    const modelP = gen("mod-1", "model");
    const legacy = gen("legacy-1");
    const all = [chatP, imageP, modelP, legacy];
    expect(candidatesForSlot(all, "chat").map((p) => p.id)).toEqual(["chat-1"]);
    expect(candidatesForSlot(all, "image").map((p) => p.id)).toEqual(["img-1", "legacy-1"]);
    expect(candidatesForSlot(all, "model").map((p) => p.id)).toEqual(["mod-1"]);
    expect(profileBelongsToSlot(imageP, "model")).toBe(false);
    expect(profileBelongsToSlot(modelP, "image")).toBe(false);
    // Legacy no-role shows on the picture card only.
    expect(profileBelongsToSlot(legacy, "image")).toBe(true);
    expect(profileBelongsToSlot(legacy, "model")).toBe(false);
    const defaults = defaultSlotIds(all);
    expect(defaults).toEqual({ chat: "chat-1", image: "img-1", model: "mod-1" });
    // And with only a legacy profile, the 3D card starts empty.
    expect(defaultSlotIds([legacy]).model).toBe("");
    expect(defaultSlotIds([legacy]).image).toBe("legacy-1");

    // A no-role workflow profile is the core's legacy 3D service:
    // it routes to the 3D card (never the picture card), while a
    // no-role protocol profile keeps the picture fallback above.
    const legacyWorkflow = gen("legacy-wf-1");
    legacyWorkflow.adapter = "workflow";
    expect(profileBelongsToSlot(legacyWorkflow, "model")).toBe(true);
    expect(profileBelongsToSlot(legacyWorkflow, "image")).toBe(false);
    expect(defaultSlotIds([legacyWorkflow]).model).toBe("legacy-wf-1");
    expect(defaultSlotIds([legacyWorkflow]).image).toBe("");
  });

  it("per-card filtered pickers and short status lines (image/3D)", () => {
    const images = [model("muse-image-1.0", "provider")];
    expect(buildModelOptions("", images).map((m) => m.modelId)).toEqual(["muse-image-1.0"]);
    expect(generationCatalogMessage({ kind: "image", models: images, listedCount: 11 })).toBe(
      "Listed 11; 1 image models.",
    );
    const models3d = [model("trellis-3d", "id-type"), model("mesh-gen", "id-type")];
    expect(generationCatalogMessage({ kind: "model", models: models3d, listedCount: 5 })).toBe(
      "Listed 5; 2 3D models.",
    );
    expect(catalogNoteFor("image", models3d)).toBeNull();
    const full = [model("chat-a", "unreported"), model("chat-b", "unreported")];
    expect(catalogNoteFor("image", full)).toContain("image output modality");
    expect(catalogNoteFor("model", full)).toContain("3D output modality");
    expect(
      connectionTestStatus(
        { ok: true, message: "Connected.", models: images, allModels: [], listedCount: 11, unfiltered: false },
        "image",
        "openai",
      ),
    ).toBe("Connected. Listed 11; 1 image models.");
  });

  it("unsaved forms use a per-slot transient catalog key", () => {
    expect(transientCatalogKey("chat")).toBe("new:chat");
    expect(catalogKeyFor(null, "chat")).toBe("new:chat");
    expect(catalogKeyFor("", "image")).toBe("new:image");
    expect(catalogKeyFor("profile-9", "chat")).toBe("profile-9");
  });
});

describe("active generation connection", () => {
  it("shows the connection the resolver uses, marked active, first", () => {
    const list: ProfileDto[] = [
      profile({
        id: "img-old",
        kind: "generation",
        adapter: "protocol",
        optionsJson: '{"role":"image"}',
        createdAtMs: 1,
      }),
      profile({
        id: "img-new",
        kind: "generation",
        adapter: "protocol",
        optionsJson: '{"role":"image"}',
        activeImage: true,
        createdAtMs: 2,
      }),
      profile({
        id: "model-old",
        kind: "generation",
        adapter: "protocol",
        optionsJson: '{"role":"model"}',
        createdAtMs: 1,
      }),
      profile({
        id: "model-new",
        kind: "generation",
        adapter: "workflow",
        optionsJson: '{"role":"model"}',
        activeModel: true,
        createdAtMs: 2,
      }),
    ];
    const slots = defaultSlotIds(list);
    expect(slots.image).toBe("img-new");
    expect(slots.model).toBe("model-new");
  });
});

describe("Settings kept open while a connection changes in chat", () => {
  const p = (id: string, over: object = {}) => ({
    id, label: id, kind: "generation", baseUrl: "http://x", modelId: null, adapter: "protocol",
    hasKey: false, optionsJson: JSON.stringify({ role: "image" }), createdAtMs: 1, updatedAtMs: 1, ...over,
  });
  const none = { chat: "", image: "", model: "" };
  it("follows a switch made in chat", () => {
    const before = [p("a", { activeImage: true }), p("b")];
    const after = [p("a"), p("b", { activeImage: true })];
    expect(nextSlotIds({ ...none, image: "a" }, before, after).image).toBe("b");
  });
  it("keeps the connection being looked at when nothing was switched", () => {
    const list = [p("a", { activeImage: true }), p("b")];
    expect(nextSlotIds({ ...none, image: "b" }, list, [...list, p("c")]).image).toBe("b");
  });
});
