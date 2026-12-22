/**
 * Pure helpers for Settings → Models: profile/card form state,
 * catalog picker contents, and the status sentences shown after
 * fetching or testing a connection. Kept free of React and Tauri
 * so the label-persistence and count-agreement rules can be
 * unit-tested directly (see modelsCatalog.test.ts).
 */

export interface ProfileDto {
  id: string;
  label: string;
  kind: string;
  baseUrl: string;
  modelId: string | null;
  adapter: string;
  optionsJson: string;
  hasKey: boolean;
  activeChat?: boolean;
  /** The connection the app would use for reference pictures. */
  activeImage?: boolean;
  /** The connection the app would use for 3D models. */
  activeModel?: boolean;
  createdAtMs: number;
  updatedAtMs: number;
}

export interface CatalogModel {
  profileId: string;
  modelId: string;
  visionCapable: boolean;
  source: string;
}

export interface ConnectionTestResult {
  ok: boolean;
  message: string;
  models: CatalogModel[];
  allModels: CatalogModel[];
  listedCount: number;
  unfiltered: boolean;
}

/** Result of a fetch: picker models plus every listed model. */
export interface CatalogFetchResult {
  models: CatalogModel[];
  allModels: CatalogModel[];
  listedCount: number;
  unfiltered: boolean;
}

export type Slot = "chat" | "image" | "model";
export type SlotIds = Record<Slot, string>;

export function optionsOf(profile: ProfileDto | null): Record<string, unknown> {
  if (!profile) return {};
  try {
    const parsed = JSON.parse(profile.optionsJson || "{}") as Record<string, unknown>;
    return typeof parsed === "object" && parsed !== null ? parsed : {};
  } catch {
    return {};
  }
}

export function roleOf(profile: ProfileDto): string | null {
  const role = optionsOf(profile).role;
  return typeof role === "string" ? role : null;
}

/**
 * Whether a profile belongs on a card: chat profiles only on the
 * chat card; generation profiles only on the card matching their
 * saved role. Legacy profiles with no role follow the core's
 * legacy resolution: a workflow profile belongs to the 3D card
 * (the picture resolver skips no-role workflow profiles), while
 * any other no-role profile keeps the picture-card fallback. A
 * not-yet-split “both” profile shows on both generation cards
 * until the backend migration splits it — it is never silently
 * shared after that.
 */
export function profileBelongsToSlot(profile: ProfileDto, slot: Slot): boolean {
  if (slot === "chat") return profile.kind === "chat";
  if (profile.kind !== "generation") return false;
  const role = roleOf(profile);
  if (role === "both") return true;
  if (role === null) {
    return slot === "model"
      ? profile.adapter === "workflow"
      : profile.adapter !== "workflow";
  }
  if (slot === "image") return role === "image";
  return role === "model";
}

/** The profiles a card's Connection dropdown may list. */
export function candidatesForSlot(profiles: ProfileDto[], slot: Slot): ProfileDto[] {
  return profiles.filter((p) => profileBelongsToSlot(p, slot));
}

export function defaultSlotIds(profiles: ProfileDto[]): SlotIds {
  const generation = profiles.filter((p) => p.kind === "generation");
  // Same legacy distinction as profileBelongsToSlot: no-role
  // workflow profiles default to the 3D card; other no-role
  // profiles keep the picture-card fallback.
  // The connection the backend resolver actually uses (the saved
  // active choice, marked by list_profiles) is shown first, so the
  // card reflects which connection Molly will use.
  const image =
    generation.find((p) => p.activeImage && profileBelongsToSlot(p, "image")) ??
    generation.find((p) => roleOf(p) === "image") ??
    generation.find((p) => roleOf(p) === null && p.adapter !== "workflow") ??
    generation.find((p) => roleOf(p) === "both");
  const model =
    generation.find((p) => p.activeModel && profileBelongsToSlot(p, "model")) ??
    generation.find((p) => roleOf(p) === "model") ??
    generation.find((p) => roleOf(p) === "both") ??
    generation.find((p) => roleOf(p) === null && p.adapter === "workflow");
  return {
    chat:
      candidatesForSlot(profiles, "chat").find((p) => p.activeChat)?.id ??
      candidatesForSlot(profiles, "chat")[0]?.id ??
      "",
    image: image?.id ?? "",
    model: model?.id ?? "",
  };
}

/** Which connection each card shows after the list was read again. A
 *  card stays on the one being looked at, unless that connection is
 *  gone or the active one was switched meanwhile (for example by
 *  Molly, in chat): then it shows the one Molly now uses. */
export function nextSlotIds(
  shown: SlotIds,
  before: ProfileDto[],
  after: ProfileDto[],
): SlotIds {
  const wasActive = defaultSlotIds(before);
  const active = defaultSlotIds(after);
  const pick = (slot: Slot): string => {
    const stillThere = after.some((p) => p.id === shown[slot] && profileBelongsToSlot(p, slot));
    const switched = wasActive[slot] !== "" && wasActive[slot] !== active[slot];
    return stillThere && !switched ? shown[slot] : active[slot];
  };
  return { chat: pick("chat"), image: pick("image"), model: pick("model") };
}

/** The profile id a card form saves against ("" = create new). */
export function profileIdForForm(profile: ProfileDto | null): string {
  return profile?.id ?? "";
}

/**
 * Inserts or replaces one profile by id. Saving an existing
 * profile therefore always updates that same row — the list can
 * never grow a second entry for the same connection.
 */
export function upsertProfile(
  profiles: ProfileDto[],
  saved: ProfileDto,
): ProfileDto[] {
  const index = profiles.findIndex((p) => p.id === saved.id);
  if (index === -1) return [...profiles, saved];
  const next = [...profiles];
  next[index] = saved;
  return next;
}

/** Editable card fields, as held in SlotCard state. */
export interface CardFormState {
  label: string;
  baseUrl: string;
  modelId: string;
  connectionType: string;
  workflowPath: string;
}

export function initialConnectionType(
  slot: Slot,
  profile: ProfileDto | null,
): string {
  const options = optionsOf(profile);
  if (slot === "chat") {
    if (typeof options.connectionType === "string") return options.connectionType;
    return profile?.baseUrl.includes("localhost") ||
      profile?.baseUrl.includes("127.0.0.1")
      ? "local"
      : "openai-compatible";
  }
  if (slot === "image") {
    if (typeof options.connectionType === "string" && options.connectionType) {
      return options.connectionType;
    }
    // New picture connections default to the OpenAI-compatible
    // endpoint (the common case); saved profiles keep their type.
    return !profile ? "openai" : profile.adapter === "openai" ? "openai" : "protocol";
  }
  return profile?.adapter === "workflow" ? "workflow" : "protocol";
}

/** The form state a card starts from for one profile (or blank). */
export function cardStateFromProfile(
  slot: Slot,
  profile: ProfileDto | null,
): CardFormState {
  const options = optionsOf(profile);
  return {
    label: profile?.label ?? "",
    baseUrl: profile?.baseUrl ?? "",
    modelId: profile?.modelId ?? "",
    connectionType: initialConnectionType(slot, profile),
    workflowPath: typeof options.workflowPath === "string" ? options.workflowPath : "",
  };
}

/**
 * Hydration rule for a mounted card: when the profile it shows
 * changes identity (including null → a just-saved profile whose
 * card remounted before the profile list arrived), take the form
 * state from that profile; when the identity is the same, keep
 * whatever the user is typing untouched.
 */
export function hydrateCardState(
  slot: Slot,
  profile: ProfileDto | null,
  hydratedId: string | null,
  current: CardFormState,
): { state: CardFormState; hydratedId: string | null } {
  const profileId = profile?.id ?? null;
  if (profileId === hydratedId) return { state: current, hydratedId };
  return { state: cardStateFromProfile(slot, profile), hydratedId: profileId };
}

/** Catalog source stamped by the backend's unfiltered fallback. */
export const UNREPORTED_SOURCE = "unreported";

/** The plain note shown under a picker the service left unfiltered. */
export const UNREPORTED_VISION_NOTE =
  "This service does not report an image input modality for its models. Select a model that supports image input.";

export function catalogHasUnreported(models: CatalogModel[]): boolean {
  return models.some((m) => m.source === UNREPORTED_SOURCE);
}

/** The plain note under an unfiltered picker, per card kind. */
export function catalogNoteFor(slot: Slot, models: CatalogModel[]): string | null {
  if (!catalogHasUnreported(models)) return null;
  if (slot === "chat") return UNREPORTED_VISION_NOTE;
  if (slot === "image") {
    return "This service does not report an image output modality for its models. Select a model that generates images.";
  }
  return "This service does not report a 3D output modality for its models. Select a model that generates 3D models.";
}

export interface ModelOption {
  modelId: string;
  visionCapable: boolean;
}

/**
 * Picker entries: the currently chosen model first (its catalog
 * entry, when listed, supplies the vision flag), then every
 * catalog model, de-duplicated by id in first-seen order.
 */
export function buildModelOptions(
  selectedModelId: string,
  catalog: CatalogModel[],
): ModelOption[] {
  const byId = new Map<string, ModelOption>();
  const offer = (modelId: string, visionCapable: boolean) => {
    const existing = byId.get(modelId);
    if (existing) existing.visionCapable = visionCapable;
    else byId.set(modelId, { modelId, visionCapable });
  };
  if (selectedModelId) offer(selectedModelId, false);
  for (const m of catalog) offer(m.modelId, m.visionCapable);
  return [...byId.values()];
}

/**
 * The picker's value after a (re)fetch: a model that is still
 * listed stays selected, an in-progress choice stays offered via
 * its synthetic option, and an empty choice stays empty — a
 * refetch never auto-selects a different model.
 */
export function resolvePickerValue(
  selectedModelId: string,
  catalog: CatalogModel[],
): string {
  void catalog;
  if (!selectedModelId) return "";
  return selectedModelId;
}

/** Catalogs key for a form that has never been saved, per slot. */
export function transientCatalogKey(slot: Slot): string {
  return `new:${slot}`;
}

export function catalogKeyFor(profileId: string | null, slot: Slot): string {
  return profileId || transientCatalogKey(slot);
}

/**
 * The chat status sentence, built only from the counts that also
 * fill the picker: `listedCount` is how many models the service
 * listed (null when only the picker list is known, as after a
 * fetch), `models` is the picker list itself, and `unfiltered`
 * marks the fallback where the service reported nothing.
 */
export function chatCatalogMessage(args: {
  listedCount: number | null;
  models: CatalogModel[];
  unfiltered?: boolean;
}): string {
  const unfiltered = args.unfiltered ?? catalogHasUnreported(args.models);
  const count = args.models.length;
  const listed = args.listedCount ?? count;
  if (listed === 0) return "That service listed no models.";
  if (unfiltered) {
    return listed === count
      ? `${count} models listed.`
      : `Listed ${listed}; ${count} look like chat models.`;
  }
  return listed === count
    ? `${count} support image input.`
    : `Listed ${listed}; ${count} support image input.`;
}

/** Short generation status line for one fetched/tested list. */
export function generationCatalogMessage(args: {
  kind: "image" | "model";
  models: CatalogModel[];
  listedCount?: number | null;
  unfiltered?: boolean;
}): string {
  const count = args.models.length;
  const listed = args.listedCount ?? count;
  if (listed === 0) return "That service listed no models.";
  const unfiltered = args.unfiltered ?? catalogHasUnreported(args.models);
  if (unfiltered) {
    return listed === count
      ? `${count} models listed.`
      : `Listed ${listed}; ${count} models.`;
  }
  const label = args.kind === "image" ? "image models" : "3D models";
  return listed === count
    ? `${count} ${label}.`
    : `Listed ${listed}; ${count} ${label}.`;
}

/** Status after an explicit Fetch or a Save-triggered fetch. */
export function fetchedCatalogStatus(
  kind: "chat" | "image" | "model",
  models: CatalogModel[],
  listedCount: number | null = null,
  unfiltered?: boolean,
): string {
  return kind === "chat"
    ? chatCatalogMessage({ listedCount, models, unfiltered })
    : generationCatalogMessage({ kind, models, listedCount, unfiltered });
}

/**
 * Status after Test connection: one short line built from the
 * same structured counts that filled the picker. Workflow and
 * no-list results keep the backend's own sentence.
 */
export function connectionTestStatus(
  result: ConnectionTestResult,
  kind: "chat" | "image" | "model",
  adapter?: string,
): string {
  if (!result.ok) return result.message;
  if (kind === "chat") {
    return `Connected. ${chatCatalogMessage({
      listedCount: result.listedCount,
      models: result.models,
      unfiltered: result.unfiltered,
    })}`;
  }
  if (adapter === "workflow") return result.message;
  if (result.listedCount === 0 && result.models.length === 0) return result.message;
  return `Connected. ${generationCatalogMessage({
    kind,
    models: result.models,
    listedCount: result.listedCount,
    unfiltered: result.unfiltered,
  })}`;
}
