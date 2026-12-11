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

export function defaultSlotIds(profiles: ProfileDto[]): SlotIds {
  const chats = profiles.filter((p) => p.kind === "chat");
  const generation = profiles.filter((p) => p.kind === "generation");
  const image =
    generation.find((p) => ["image", "both"].includes(roleOf(p) ?? "")) ??
    generation.find((p) => p.adapter !== "workflow") ??
    generation[0];
  const model =
    generation.find((p) => ["model", "both"].includes(roleOf(p) ?? "")) ?? generation[0];
  return {
    chat: chats[0]?.id ?? "",
    image: image?.id ?? "",
    model: model?.id ?? "",
  };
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
  if (slot === "image") return "protocol";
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
  "This service doesn't say which models can see pictures. Pick one you know can.";

export function catalogHasUnreported(models: CatalogModel[]): boolean {
  return models.some((m) => m.source === UNREPORTED_SOURCE);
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
  if (args.listedCount !== null) {
    const listed = args.listedCount;
    if (listed === 0) {
      return "That service listed no models Molly can use yet — add one by hand below, then Save.";
    }
    if (unfiltered) {
      return listed === count
        ? `That service listed ${listed} model(s). ${UNREPORTED_VISION_NOTE}`
        : `That service listed ${listed} model(s), ${count} of them look like chat models. ${UNREPORTED_VISION_NOTE}`;
    }
    return `That service listed ${listed} model(s), ${count} can see pictures — pick one above, then Save.`;
  }
  if (count === 0) {
    return "That service listed no picture-capable models Molly can use — add one by hand below, then Save.";
  }
  if (unfiltered) {
    return `Molly found ${count} model(s) there. ${UNREPORTED_VISION_NOTE}`;
  }
  return `Molly found ${count} model(s) that can see pictures — pick one above, then Save.`;
}

/** The generation status sentence for one fetched list. */
export function generationCatalogMessage(models: CatalogModel[]): string {
  if (models.length === 0) {
    return "That service listed no models. Add one by hand below.";
  }
  return `Molly found ${models.length} model(s) from that service — pick one above, then Save.`;
}

/** Status after an explicit Fetch (not a test, not a save). */
export function fetchedCatalogStatus(
  kind: "chat" | "generation",
  models: CatalogModel[],
): string {
  return kind === "chat"
    ? chatCatalogMessage({ listedCount: null, models })
    : generationCatalogMessage(models);
}

/**
 * Status after Test connection. Chat counts come from the same
 * structured result that filled the picker; generation keeps the
 * service's own sentence but rebuilds its model count from the
 * returned list, so the words and the picker cannot disagree.
 */
export function connectionTestStatus(
  result: ConnectionTestResult,
  kind: "chat" | "generation",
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
  if (adapter === "workflow" || result.models.length === 0) return result.message;
  const head = result.message.split(" Molly found")[0];
  return `${head} Molly found ${result.models.length} model(s) there — pick one above, then Save.`;
}
