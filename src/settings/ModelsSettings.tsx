import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import SettingsHeader from "./SettingsHeader";
import { getTokenBudget, setTokenBudget } from "../agents/chat";
import {
  buildModelOptions,
  candidatesForSlot,
  cardStateFromProfile,
  catalogKeyFor,
  catalogNoteFor,
  connectionTestStatus,
  fetchedCatalogStatus,
  hydrateCardState,
  nextSlotIds,
  profileBelongsToSlot,
  profileIdForForm,
  resolvePickerValue,
  transientCatalogKey,
  upsertProfile,
  type CatalogFetchResult,
  type CatalogModel,
  type ConnectionTestResult,
  type ProfileDto,
  type Slot,
  type SlotIds,
} from "./modelsCatalog";

export type { CatalogModel, ProfileDto } from "./modelsCatalog";

interface ServiceCapabilities {
  protocol: string;
  inputs: string[];
  outputs: string[];
  supportsEdit: boolean;
  reportsProgress: boolean;
}

interface ExportDirView {
  path: string;
  isCustom: boolean;
}

interface Props {
  onOpenAppearance: () => void;
  onChanged: () => void;
  /** A connection Molly just added in chat: show that card with
   *  this profile selected so its key can be entered here. */
  focusRequest?: { slot: Slot; profileId: string; nonce: number } | null;
  /** Bumped when a connection changed outside this screen. */
  reloadNonce?: number;
}

const SLOT_INFO: Record<
  Slot,
  { title: string; subtitle: string; urlLabel: string; intro: string }
> = {
  chat: {
    title: "Vision compatible language model",
    subtitle: "Chat",
    urlLabel: "Base URL",
    intro: "Molly chats with this model, which must support image input.",
  },
  image: {
    title: "Image generation",
    subtitle: "Reference pictures",
    urlLabel: "Base URL",
    intro: "Makes the reference picture you approve before a model is made.",
  },
  model: {
    title: "3D asset generation",
    subtitle: "3D models",
    urlLabel: "Endpoint",
    intro: "Makes the finished GLB from your confirmed brief.",
  },
};

interface CardForm {
  id: string;
  label: string;
  baseUrl: string;
  apiKey: string;
  modelId: string;
  connectionType: string;
  workflowPath: string;
}

interface SlotCardProps {
  slot: Slot;
  profile: ProfileDto | null;
  candidates: ProfileDto[];
  selectedId: string;
  catalog: CatalogModel[];
  allCatalog: CatalogModel[];
  busy: boolean;
  statusText: string | null;
  testOk: boolean | null;
  nonce: number;
  onSelectConnection: (id: string) => void;
  onSave: (slot: Slot, form: CardForm) => void;
  onTest: (slot: Slot, form: CardForm, revision: number) => void;
  onFormEdited: (slot: Slot, revision: number) => void;
  onDelete: (profile: ProfileDto) => void;
  onFetchModels: (profile: ProfileDto) => void;
  onAddManual: (profile: ProfileDto, modelId: string) => Promise<void>;
  onCapabilities: (profile: ProfileDto) => void;
}

function SlotCard(props: SlotCardProps) {
  const {
    slot,
    profile,
    candidates,
    selectedId,
    catalog,
    allCatalog,
    busy,
    statusText,
    testOk,
    onSelectConnection,
    onSave,
    onTest,
    onFormEdited,
    onDelete,
    onFetchModels,
    onAddManual,
    onCapabilities,
  } = props;
  const info = SLOT_INFO[slot];
  const initial = cardStateFromProfile(slot, profile);
  const [label, setLabel] = useState(initial.label);
  const [baseUrl, setBaseUrl] = useState(initial.baseUrl);
  const [apiKey, setApiKey] = useState("");
  const [modelId, setModelId] = useState(initial.modelId);
  const [connectionType, setConnectionType] = useState<string>(initial.connectionType);
  const [workflowPath, setWorkflowPath] = useState<string>(initial.workflowPath);
  const [manualModel, setManualModel] = useState("");
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [showAll, setShowAll] = useState(false);
  // Bumped on every field edit in this card; the connection test
  // captures it so a result arriving after further edits (or a
  // newer test) is ignored instead of overwriting fresh state.
  const formRevisionRef = useRef(0);

  // Hydrate when the profile this card shows changes identity.
  // Saving remounts the card before the refreshed profile list
  // lands, which used to leave the fields blank even though the
  // connection saved fine; this fills them from the saved
  // profile without ever clobbering typing for the same profile.
  const hydratedIdRef = useRef<string | null>(profile?.id ?? null);
  useEffect(() => {
    const { state, hydratedId } = hydrateCardState(slot, profile, hydratedIdRef.current, {
      label,
      baseUrl,
      modelId,
      connectionType,
      workflowPath,
    });
    const identityChanged = hydratedIdRef.current !== hydratedId;
    hydratedIdRef.current = hydratedId;
    if (identityChanged) setShowAll(false);
    if (state.label !== label) setLabel(state.label);
    if (state.baseUrl !== baseUrl) setBaseUrl(state.baseUrl);
    if (state.modelId !== modelId) setModelId(state.modelId);
    if (state.connectionType !== connectionType) setConnectionType(state.connectionType);
    if (state.workflowPath !== workflowPath) setWorkflowPath(state.workflowPath);
    // profile identity is the trigger; field values are read
    // through the pure helper above.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [profile]);

  const form = (): CardForm => ({
    id: profileIdForForm(profile),
    label: label.trim(),
    baseUrl: baseUrl.trim(),
    apiKey,
    modelId: modelId.trim(),
    connectionType,
    workflowPath: workflowPath.trim(),
  });

  const badge =
    testOk === true
      ? { text: "Connected", tone: "success" }
      : testOk === false
        ? { text: "Needs attention", tone: "warning" }
        : !profile
          ? { text: "Not connected", tone: "muted" }
          : slot === "chat" && !modelId.trim()
            ? // Saved but with no model chosen: Molly still cannot
              // chat with it, so do not claim all is well.
              { text: "Needs a model", tone: "warning" }
            : { text: "Saved", tone: "success" };

  const pickerCatalog = showAll && allCatalog.length > 0 ? allCatalog : catalog;
  const modelOptions = buildModelOptions(modelId, pickerCatalog);
  const catalogNote = catalogNoteFor(slot, catalog);

  return (
    <section
      className="model-card"
      id={`settings-card-${slot}`}
      aria-label={info.title}
      onChangeCapture={() => {
        formRevisionRef.current += 1;
        onFormEdited(slot, formRevisionRef.current);
      }}
    >
      <div className="model-card-head">
        <div>
          <h2 className="model-card-title">{info.title}</h2>
          <p className="model-card-subtitle">{info.subtitle}</p>
        </div>
        <span className={`badge badge-${badge.tone}`}>{badge.text}</span>
      </div>
      <p className="model-card-intro">{info.intro}</p>
      {candidates.length > 0 || profile ? (
        <div className="model-field">
          <label htmlFor={`${slot}-connection`}>Connection</label>
          <select
            id={`${slot}-connection`}
            value={selectedId}
            onChange={(e) => onSelectConnection(e.target.value)}
            aria-label={`Connection for ${info.title}`}
          >
            <option value="">New connection</option>
            {candidates.map((p) => (
              <option key={p.id} value={p.id}>
                {p.label}
              </option>
            ))}
          </select>
        </div>
      ) : null}
      <div className="model-fields">
        <div className="model-field">
          <label htmlFor={`${slot}-provider`}>Provider</label>
          <input
            id={`${slot}-provider`}
            value={label}
            onChange={(e) => setLabel(e.target.value)}
            placeholder={slot === "chat" ? "My chat service" : "My service"}
            aria-label={`${info.title} provider name`}
          />
        </div>
        <div className="model-field">
          <label htmlFor={`${slot}-connection-type`}>Connection type</label>
          {slot === "chat" ? (
            <select
              id={`${slot}-connection-type`}
              value={connectionType}
              onChange={(e) => setConnectionType(e.target.value)}
              aria-label="Chat connection type"
            >
              <option value="openai-compatible">OpenAI-compatible endpoint</option>
              <option value="local">Local server</option>
            </select>
          ) : slot === "image" ? (
            <select
              id={`${slot}-connection-type`}
              value={connectionType}
              onChange={(e) => setConnectionType(e.target.value)}
              aria-label="Image connection type"
            >
              <option value="openai">OpenAI-compatible endpoint</option>
              <option value="protocol">Molly service protocol</option>
            </select>
          ) : (
            <select
              id={`${slot}-connection-type`}
              value={connectionType}
              onChange={(e) => setConnectionType(e.target.value)}
              aria-label="3D connection type"
            >
              <option value="protocol">Molly service protocol</option>
              <option value="workflow">Local server (workflow adapter)</option>
            </select>
          )}
        </div>
        <div className="model-field">
          <label htmlFor={`${slot}-url`}>{info.urlLabel}</label>
          <input
            id={`${slot}-url`}
            className="mono-input"
            value={baseUrl}
            onChange={(e) => setBaseUrl(e.target.value)}
            placeholder={
              slot === "chat"
                ? connectionType === "local"
                  ? "http://localhost:1234/v1"
                  : "https://your-endpoint.example/v1"
                : slot === "image"
                  ? connectionType === "openai"
                    ? "https://your-endpoint.example/v1"
                    : "http://localhost:8000"
                  : "Paste the endpoint your service shows after it starts"
            }
            aria-label={`${info.title} ${info.urlLabel}`}
          />
        </div>
        <div className="model-field">
          <label htmlFor={`${slot}-key`}>API key</label>
          <input
            id={`${slot}-key`}
            type="password"
            autoComplete="off"
            value={apiKey}
            onChange={(e) => setApiKey(e.target.value)}
            placeholder={
              profile?.hasKey ? "Key saved •••" : "Saved on this computer only"
            }
            aria-label={`${info.title} API key`}
          />
        </div>
        {slot === "chat" ? (
          <div className="model-field">
            <label htmlFor={`${slot}-model`}>Model</label>
            <select
              id={`${slot}-model`}
              value={resolvePickerValue(modelId, catalog)}
              onChange={(e) => setModelId(e.target.value)}
              aria-label="Chat model"
            >
              <option value="">Choose a model…</option>
              {modelOptions.map((m) => (
                <option key={m.modelId} value={m.modelId}>
                  {m.modelId}
                  {m.visionCapable ? " (supports image input)" : ""}
                </option>
              ))}
            </select>
            <span className="model-field-hint">
              {catalogNote ?? "Only models that accept image input are listed."}
            </span>
          </div>
        ) : catalog.length > 0 ? (
          <div className="model-field">
            <label htmlFor={`${slot}-model`}>Model</label>
            <select
              id={`${slot}-model`}
              value={resolvePickerValue(modelId, catalog)}
              onChange={(e) => setModelId(e.target.value)}
              aria-label={`${info.title} model`}
            >
              <option value="">Choose a model…</option>
              {modelOptions.map((m) => (
                <option key={m.modelId} value={m.modelId}>
                  {m.modelId}
                </option>
              ))}
            </select>
            {catalogNote ? (
              <span className="model-field-hint">{catalogNote}</span>
            ) : null}
            {allCatalog.length > catalog.length ? (
              <label className="model-field-hint">
                <input
                  type="checkbox"
                  checked={showAll}
                  onChange={(e) => setShowAll(e.target.checked)}
                  aria-label="Show all models"
                />{" "}
                Show all models
              </label>
            ) : null}
          </div>
        ) : (
          <div className="model-field">
            <label htmlFor={`${slot}-model`}>Model name</label>
            <input
              id={`${slot}-model`}
              className="mono-input"
              value={modelId}
              onChange={(e) => setModelId(e.target.value)}
              placeholder={slot === "image" ? "picture-model" : "model-name"}
              aria-label={`${info.title} model name`}
            />
          </div>
        )}
        {slot === "model" && connectionType === "workflow" ? (
          <div className="model-field">
            <label htmlFor={`${slot}-workflow`}>Workflow file (optional)</label>
            <input
              id={`${slot}-workflow`}
              value={workflowPath}
              onChange={(e) => setWorkflowPath(e.target.value)}
              placeholder="Leave empty for the bundled workflow"
              aria-label="Workflow file path"
            />
          </div>
        ) : null}
      </div>
      {profile ? (
        <div className="model-card-tools">
          <button
            type="button"
            className="btn"
            disabled={busy}
            onClick={() => onFetchModels(profile)}
          >
            Fetch models
          </button>
          <input
            className="model-manual-input"
            value={manualModel}
            onChange={(e) => setManualModel(e.target.value)}
            placeholder="Add a model by hand"
            aria-label="Add a model by hand"
          />
          <button
            type="button"
            className="btn"
            disabled={busy || !manualModel.trim()}
            onClick={async () => {
              const submitted = manualModel.trim();
              try {
                await onAddManual(profile, submitted);
                // Clear only on success, and only if the user has
                // not typed newer text while it was in flight.
                setManualModel((prev) => (prev.trim() === submitted ? "" : prev));
              } catch {
                // Retain the submitted text so it can be retried;
                // the failure status is shown by the parent.
              }
            }}
          >
            Add model
          </button>
        </div>
      ) : null}
      {statusText ? (
        <p className="model-card-status" role="status">
          {statusText}
        </p>
      ) : null}
      <div className="model-card-actions">
        <div className="model-card-actions-left">
          {slot !== "chat" && profile ? (
            <button
              type="button"
              className="btn btn-ghost"
              onClick={() => onCapabilities(profile)}
            >
              What it takes
            </button>
          ) : null}
          {profile ? (
            confirmDelete ? (
              <>
                <span className="model-card-note">Remove this connection and its key?</span>
                <button
                  type="button"
                  className="btn btn-danger-ghost"
                  disabled={busy}
                  onClick={() => {
                    setConfirmDelete(false);
                    onDelete(profile);
                  }}
                >
                  Yes, remove it
                </button>
                <button
                  type="button"
                  className="btn btn-ghost"
                  onClick={() => setConfirmDelete(false)}
                >
                  Keep it
                </button>
              </>
            ) : (
              <button
                type="button"
                className="btn btn-ghost"
                onClick={() => setConfirmDelete(true)}
              >
                Remove
              </button>
            )
          ) : null}
        </div>
        <div className="model-card-actions-right">
          <button
            type="button"
            className="btn"
            disabled={busy || !baseUrl.trim()}
            title={
              !baseUrl.trim() ? "Add the service address first, then test it" : undefined
            }
            onClick={() => onTest(slot, form(), formRevisionRef.current)}
          >
            Test connection
          </button>
          <button
            type="button"
            className="btn btn-primary"
            disabled={busy || !label.trim() || !baseUrl.trim()}
            onClick={() => onSave(slot, form())}
          >
            Save
          </button>
        </div>
      </div>
    </section>
  );
}

/**
 * Settings → Models: the three connection cards (vision chat model,
 * image generation, 3D asset generation) over the Milestone 2
 * backend. Each card owns its profiles: a connection saved on one
 * card never appears in, or is reused by, another card.
 */
export default function ModelsSettings({
  onOpenAppearance,
  onChanged,
  focusRequest,
  reloadNonce = 0,
}: Props) {
  const [profiles, setProfiles] = useState<ProfileDto[]>([]);
  const [catalogs, setCatalogs] = useState<Record<string, CatalogModel[]>>({});
  const [allCatalogs, setAllCatalogs] = useState<Record<string, CatalogModel[]>>({});
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [selected, setSelected] = useState<SlotIds>({ chat: "", image: "", model: "" });
  // Connection-test sequencing per card: a result applies only if
  // it is still the newest test for that card and the card's form
  // has not been edited since the test began.
  const testSeqRef = useRef<Record<Slot, number>>({ chat: 0, image: 0, model: 0 });
  const formSeqRef = useRef<Record<Slot, number>>({ chat: 0, image: 0, model: 0 });
  // Card-reset counters are per slot (remount keys): bumping one
  // card's counter must never remount — and so discard unsaved
  // edits from — the other cards.
  const [nonces, setNonces] = useState<Record<Slot, number>>({
    chat: 0,
    image: 0,
    model: 0,
  });
  const bumpNonce = (slot: Slot) => {
    // Remounting discards the card instance (and its local
    // formRevisionRef, which restarts at 0): reset the parent
    // sequence to match and invalidate any in-flight test from
    // the previous instance so its late reply cannot overwrite
    // the fresh card's "Checking…" status.
    testSeqRef.current[slot] += 1;
    formSeqRef.current[slot] = 0;
    setNonces((prev) => ({ ...prev, [slot]: prev[slot] + 1 }));
  };
  const [statusByProfile, setStatusByProfile] = useState<Record<string, string>>({});
  const [testOk, setTestOk] = useState<Record<string, boolean>>({});
  const [exportDir, setExportDir] = useState<ExportDirView | null>(null);
  const [exportDirInput, setExportDirInput] = useState<string | null>(null);
  const [exportDirStatus, setExportDirStatus] = useState("");
  const [budgetInput, setBudgetInput] = useState("");
  const [budgetStatus, setBudgetStatus] = useState("");

  // The list as last read, to notice a connection switched in chat.
  const lastListRef = useRef<ProfileDto[]>([]);
  const load = useCallback(async () => {
    try {
      const list = await invoke<ProfileDto[]>("list_profiles");
      const before = lastListRef.current;
      lastListRef.current = list;
      setProfiles(list);
      setSelected((prev) => nextSlotIds(prev, before, list));
      const entries = await Promise.all(
        list.map(async (p) => {
            try {
              const models = await invoke<CatalogModel[]>("list_model_catalog", {
                profileId: p.id,
              });
              return [p.id, models] as const;
            } catch {
              return [p.id, [] as CatalogModel[]] as const;
            }
          }),
      );
      setCatalogs(Object.fromEntries(entries));
      setAllCatalogs({});
      setLoaded(true);
    } catch {
      setLoaded(true);
    }
  }, []);

  useEffect(() => {
    void load();
    void invoke<ExportDirView>("get_export_dir")
      .then((dir) => setExportDir(dir))
      .catch(() => {});
    void getTokenBudget()
      .then((budget) => {
        if (budget !== null) setBudgetInput(String(budget));
      })
      .catch(() => {});
  }, [load]);

  // This screen stays open behind the others, so a connection added
  // or switched in chat is read again here (typing is kept).
  const seenReloadRef = useRef(reloadNonce);
  useEffect(() => {
    if (seenReloadRef.current === reloadNonce) return;
    seenReloadRef.current = reloadNonce;
    void load();
  }, [reloadNonce, load]);

  // A connection Molly added in chat opens here selected, with
  // the one-step-left status on its card.
  const appliedFocusNonce = useRef<number | null>(null);
  useEffect(() => {
    if (!focusRequest || !loaded) return;
    if (appliedFocusNonce.current === focusRequest.nonce) return;
    const { slot, profileId } = focusRequest;
    const found = profiles.find(
      (p) => p.id === profileId && profileBelongsToSlot(p, slot),
    );
    if (!found) return;
    appliedFocusNonce.current = focusRequest.nonce;
    setSelected((prev) =>
      prev[slot] === profileId ? prev : { ...prev, [slot]: profileId },
    );
    // Same remount lifecycle as bumpNonce: invalidate any
    // in-flight test and resync the revision check for the
    // fresh card instance.
    testSeqRef.current[slot] += 1;
    formSeqRef.current[slot] = 0;
    setNonces((prev) => ({ ...prev, [slot]: prev[slot] + 1 }));
    setStatus(profileId, "Add your key here to finish.");
    document
      .getElementById(`settings-card-${slot}`)
      ?.scrollIntoView({ block: "start" });
  }, [focusRequest, loaded, profiles]);

  const setStatus = (profileId: string, text: string) =>
    setStatusByProfile((prev) => ({ ...prev, [profileId]: text }));

  const save = async (slot: Slot, form: CardForm) => {
    if (busy) return;
    setBusy(true);
    try {
      const options: Record<string, unknown> =
        slot === "chat"
          ? { connectionType: form.connectionType }
          : {
              role: slot,
              connectionType: form.connectionType,
              ...(slot === "model" &&
              form.connectionType === "workflow" &&
              form.workflowPath
                ? { workflowPath: form.workflowPath }
                : {}),
            };
      const adapter =
        slot === "model" && form.connectionType === "workflow"
          ? "workflow"
          : slot === "image" && form.connectionType === "openai"
            ? "openai"
            : "protocol";
      const saved = await invoke<ProfileDto>("save_profile", {
        input: {
          id: form.id || null,
          label: form.label,
          kind: slot === "chat" ? "chat" : "generation",
          baseUrl: form.baseUrl,
          modelId: form.modelId || null,
          // An emptied model dropdown is an explicit clear, distinct
          // from an update that leaves the model untouched (the form
          // state carries the existing model in that case).
          clearModel: !form.modelId.trim(),
          adapter,
          optionsJson: JSON.stringify(options),
          apiKey: form.apiKey,
        },
      });
      // Merge the saved profile in immediately and only remount
      // the cards after the reload below, so the remounted card
      // hydrates from the saved profile (label and all) instead
      // of mounting blank against a not-yet-loaded list.
      setProfiles((prev) => upsertProfile(prev, saved));
      setSelected((prev) => ({ ...prev, [slot]: saved.id }));
      await load();
      bumpNonce(slot);
      onChanged();
      if (slot === "chat" && form.modelId.trim()) {
        setStatus(
          saved.id,
          `Molly will chat with ${form.modelId.trim()} on ${saved.label} now.`,
        );
      }
      // Setting an API key (or saving with one already stored)
      // auto-fetches the service's models into the picker above.
      const keySet = Boolean(form.apiKey.trim()) || saved.hasKey;
      if (slot === "chat") {
        try {
          const result = await invoke<CatalogFetchResult>("fetch_model_catalog", {
            profileId: saved.id,
          });
          setCatalogs((prev) => ({ ...prev, [saved.id]: result.models }));
          setAllCatalogs((prev) => ({ ...prev, [saved.id]: result.allModels }));
          if (!form.modelId.trim()) {
            setStatus(
              saved.id,
              fetchedCatalogStatus("chat", result.models, result.listedCount, result.unfiltered),
            );
          }
        } catch (error) {
          setStatus(
            saved.id,
            `Saved, but Molly couldn't fetch its model list: ${String(error)}`,
          );
        }
      } else if (keySet) {
        try {
          const result = await invoke<CatalogFetchResult>("fetch_generation_models", {
            profileId: saved.id,
          });
          setCatalogs((prev) => ({ ...prev, [saved.id]: result.models }));
          setAllCatalogs((prev) => ({ ...prev, [saved.id]: result.allModels }));
          setStatus(
            saved.id,
            fetchedCatalogStatus(slot, result.models, result.listedCount, result.unfiltered),
          );
        } catch (error) {
          setStatus(saved.id, `Saved. ${String(error)}`);
        }
      }
    } catch (error) {
      setStatus(selected[slot] || slot, String(error));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (profile: ProfileDto) => {
    if (busy) return;
    setBusy(true);
    // Only the slot(s) showing this profile reset; other cards
    // keep their mounted state and unsaved edits.
    const affected = (["chat", "image", "model"] as Slot[]).filter(
      (s) => selected[s] === profile.id,
    );
    try {
      await invoke("delete_profile", { profileId: profile.id });
      setSelected((prev) => ({
        chat: prev.chat === profile.id ? "" : prev.chat,
        image: prev.image === profile.id ? "" : prev.image,
        model: prev.model === profile.id ? "" : prev.model,
      }));
      await load();
      affected.forEach(bumpNonce);
      onChanged();
    } catch (error) {
      setStatus(profile.id, String(error));
    } finally {
      setBusy(false);
    }
  };

  // Test connection uses the form as typed — including a key
  // that has not been saved yet (in memory only; only Save
  // persists a key) — and fills the picker from the same result
  // the status line counts from.
  const test = async (slot: Slot, form: CardForm, revision: number) => {
    const seq = ++testSeqRef.current[slot];
    const isStale = () =>
      testSeqRef.current[slot] !== seq || formSeqRef.current[slot] !== revision;
    const statusKey = form.id || slot;
    const kind = slot === "chat" ? "chat" : slot === "image" ? "image" : "model3d";
    const adapter =
      slot === "chat"
        ? "protocol"
        : slot === "image"
          ? form.connectionType === "openai"
            ? "openai"
            : "protocol"
          : form.connectionType === "workflow"
            ? "workflow"
            : "protocol";
    setStatus(statusKey, "Checking…");
    try {
      const result = await invoke<ConnectionTestResult>("test_profile", {
        profileId: form.id || null,
        apiKey: form.apiKey.trim() ? form.apiKey : null,
        baseUrl: form.baseUrl,
        kind,
        adapter,
      });
      if (isStale()) return;
      setTestOk((prev) => ({ ...prev, [statusKey]: result.ok }));
      if (result.ok && adapter !== "workflow") {
        // Replace even with an empty list: a service that listed
        // no models must not leave stale options behind (an
        // explicitly selected model stays offered separately by
        // buildModelOptions). The workflow adapter does not list
        // models at all, so its empty result changes nothing.
        setCatalogs((prev) => ({
          ...prev,
          [catalogKeyFor(form.id || null, slot)]: result.models,
        }));
        setAllCatalogs((prev) => ({
          ...prev,
          [catalogKeyFor(form.id || null, slot)]: result.allModels,
        }));
      }
      setStatus(statusKey, connectionTestStatus(result, slot, adapter));
    } catch (error) {
      if (isStale()) return;
      setTestOk((prev) => ({ ...prev, [statusKey]: false }));
      setStatus(statusKey, String(error));
    }
  };

  const capabilities = async (profile: ProfileDto) => {
    try {
      const caps = await invoke<ServiceCapabilities>("service_capabilities", {
        profileId: profile.id,
      });
      const takes: string[] = [];
      if (caps.inputs.includes("text")) takes.push("a written description");
      if (caps.inputs.includes("image")) takes.push("a reference picture");
      setStatus(
        profile.id,
        takes.length > 0
          ? `That service takes ${takes.join(" or ")} and returns ${caps.outputs.join(", ") || "files"}.`
          : "That service doesn't say whether it takes a description or a picture yet.",
      );
    } catch (error) {
      setStatus(profile.id, String(error));
    }
  };

  const fetchModels = async (profile: ProfileDto) => {
    const slot =
      (Object.keys(selected) as Slot[]).find((s) => selected[s] === profile.id) ??
      (profile.kind === "chat" ? "chat" : "model");
    try {
      const result = await invoke<CatalogFetchResult>(
        slot === "chat" ? "fetch_model_catalog" : "fetch_generation_models",
        {
          profileId: profile.id,
        },
      );
      setCatalogs((prev) => ({ ...prev, [profile.id]: result.models }));
      setAllCatalogs((prev) => ({ ...prev, [profile.id]: result.allModels }));
      setStatus(
        profile.id,
        fetchedCatalogStatus(slot, result.models, result.listedCount, result.unfiltered),
      );
    } catch (error) {
      setStatus(profile.id, String(error));
    }
  };

  const addManual = async (profile: ProfileDto, modelId: string) => {
    if (busy) return;
    setBusy(true);
    try {
      await invoke("add_manual_model", { profileId: profile.id, modelId });
      const models = await invoke<CatalogModel[]>("list_model_catalog", {
        profileId: profile.id,
      });
      setCatalogs((prev) => ({ ...prev, [profile.id]: models }));
      setStatus(profile.id, `Added “${modelId}”.`);
    } catch (error) {
      setStatus(profile.id, String(error));
      // Propagate so the card retains the submitted model text.
      throw error;
    } finally {
      setBusy(false);
    }
  };

  const saveExportDir = async (path: string) => {
    try {
      const dir = await invoke<ExportDirView>("set_export_dir", { path });
      setExportDir(dir);
      setExportDirInput(null);
      setExportDirStatus(
        dir.isCustom
          ? "Exports will go to the folder you chose."
          : "Exports will go to your Downloads folder.",
      );
    } catch (error) {
      setExportDirStatus(String(error));
    }
  };

  const saveBudget = async () => {
    // The whole trimmed input must be a nonnegative safe integer
    // (0 is the explicit no-limit value). Anything else — junk,
    // a sign, a decimal point, trailing text — is refused without
    // changing the saved cap or claiming success.
    const trimmed = budgetInput.trim();
    const value = /^\d+$/.test(trimmed) ? Number(trimmed) : NaN;
    if (!Number.isSafeInteger(value) || value < 0) {
      setBudgetStatus("Enter a whole number of tokens (0 means no limit).");
      return;
    }
    try {
      await setTokenBudget(value);
      setBudgetStatus("Token budget saved.");
    } catch (error) {
      setBudgetStatus(String(error));
    }
  };

  const profileFor = (slot: Slot): ProfileDto | null => {
    const id = selected[slot];
    const found = profiles.find((p) => p.id === id) ?? null;
    // A profile saved on another card is never shown here.
    return found && profileBelongsToSlot(found, slot) ? found : null;
  };

  const candidatesFor = (slot: Slot): ProfileDto[] => candidatesForSlot(profiles, slot);

  const renderCard = (slot: Slot) => {
    const profile = profileFor(slot);
    return (
      <SlotCard
        key={`${slot}-${selected[slot] || "new"}-${nonces[slot]}`}
        slot={slot}
        profile={profile}
        candidates={candidatesFor(slot)}
        selectedId={selected[slot]}
        catalog={
          profile
            ? catalogs[profile.id] ?? []
            : catalogs[transientCatalogKey(slot)] ?? []
        }
        allCatalog={
          profile
            ? allCatalogs[profile.id] ?? []
            : allCatalogs[transientCatalogKey(slot)] ?? []
        }
        busy={busy}
        statusText={profile ? statusByProfile[profile.id] ?? null : statusByProfile[slot] ?? null}
        testOk={profile ? testOk[profile.id] ?? null : testOk[slot] ?? null}
        nonce={nonces[slot]}
        onSelectConnection={(id) => {
          setSelected((prev) => ({ ...prev, [slot]: id }));
          if (id === "") {
            setCatalogs((prev) => {
              const next = { ...prev };
              delete next[transientCatalogKey(slot)];
              return next;
            });
            setAllCatalogs((prev) => {
              const next = { ...prev };
              delete next[transientCatalogKey(slot)];
              return next;
            });
          }
          bumpNonce(slot);
        }}
        onSave={save}
        onTest={test}
        onFormEdited={(s, revision) => {
          formSeqRef.current[s] = revision;
        }}
        onDelete={remove}
        onFetchModels={fetchModels}
        onAddManual={addManual}
        onCapabilities={capabilities}
      />
    );
  };

  return (
    <div className="settings-screen" aria-label="Settings, Models">
      <div className="settings-head">
        <h1 className="screen-title">Models</h1>
        <SettingsHeader
          active="models"
          onModels={() => {}}
          onAppearance={onOpenAppearance}
        />
      </div>
      <div className="settings-scroll">
      {loaded ? (
        <>
          {renderCard("chat")}
          {renderCard("image")}
          {renderCard("model")}
          <section className="model-card" aria-label="Export folder">
            <div className="model-card-head">
              <div>
                <h2 className="model-card-title">Export folder</h2>
                <p className="model-card-subtitle">Where Export GLB saves your models</p>
              </div>
            </div>
            <div className="model-card-tools">
              <input
                className="model-manual-input mono-input"
                value={exportDirInput ?? exportDir?.path ?? ""}
                onChange={(e) => setExportDirInput(e.target.value)}
                placeholder="Downloads (system folder)"
                aria-label="Export folder"
              />
              <button
                type="button"
                className="btn btn-primary"
                onClick={() => void saveExportDir(exportDirInput ?? exportDir?.path ?? "")}
              >
                Save folder
              </button>
              {exportDir?.isCustom ? (
                <button type="button" className="btn" onClick={() => void saveExportDir("")}>
                  Use Downloads folder
                </button>
              ) : null}
            </div>
            <p className="model-card-note">
              {exportDirStatus ||
                (exportDir
                  ? exportDir.isCustom
                    ? "Exports go to the folder above."
                    : "Exports go to your Downloads folder."
                  : "Exports go to your Downloads folder unless you change it here.")}
            </p>
          </section>
          <section className="model-card" aria-label="Token budget">
            <div className="model-card-head">
              <div>
                <h2 className="model-card-title">Token budget</h2>
                <p className="model-card-subtitle">Per conversation · 0 means no limit</p>
              </div>
            </div>
            <div className="model-card-tools">
              <input
                className="model-manual-input mono-input"
                value={budgetInput}
                onChange={(e) => setBudgetInput(e.target.value)}
                inputMode="numeric"
                placeholder="No limit"
                aria-label="Token budget for this conversation"
              />
              <button type="button" className="btn" onClick={() => void saveBudget()}>
                Save budget
              </button>
            </div>
            <p className="model-card-note">
              {budgetStatus || "Molly stops and explains before going over this."}
            </p>
          </section>
        </>
      ) : (
        <p className="screen-muted">Loading your connections…</p>
      )}
      </div>
    </div>
  );
}
