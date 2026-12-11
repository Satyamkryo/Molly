import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import SettingsHeader from "./SettingsHeader";
import { getTokenBudget, setTokenBudget } from "../agents/chat";
import {
  buildModelOptions,
  cardStateFromProfile,
  catalogHasUnreported,
  catalogKeyFor,
  connectionTestStatus,
  defaultSlotIds,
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
}

const SLOT_INFO: Record<
  Slot,
  { title: string; subtitle: string; urlLabel: string; intro: string }
> = {
  chat: {
    title: "Vision compatible language model",
    subtitle: "Chat",
    urlLabel: "Base URL",
    intro: "Molly chats with this model, and it must be able to see pictures.",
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
  busy: boolean;
  sharedNote: string | null;
  statusText: string | null;
  testOk: boolean | null;
  nonce: number;
  onSelectConnection: (id: string) => void;
  onSave: (slot: Slot, form: CardForm) => void;
  onTest: (slot: Slot, form: CardForm) => void;
  onDelete: (profile: ProfileDto) => void;
  onFetchModels: (profile: ProfileDto) => void;
  onAddManual: (profile: ProfileDto, modelId: string) => void;
  onCapabilities: (profile: ProfileDto) => void;
}

function SlotCard(props: SlotCardProps) {
  const {
    slot,
    profile,
    candidates,
    selectedId,
    catalog,
    busy,
    sharedNote,
    statusText,
    testOk,
    onSelectConnection,
    onSave,
    onTest,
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
    hydratedIdRef.current = hydratedId;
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
          : { text: "Saved", tone: "success" };

  const modelOptions = buildModelOptions(modelId, catalog);
  const unreported = catalogHasUnreported(catalog);

  return (
    <section className="model-card" aria-label={info.title}>
      <div className="model-card-head">
        <div>
          <h2 className="model-card-title">{info.title}</h2>
          <p className="model-card-subtitle">{info.subtitle}</p>
        </div>
        <span className={`badge badge-${badge.tone}`}>{badge.text}</span>
      </div>
      <p className="model-card-intro">{info.intro}</p>
      {sharedNote ? <p className="model-card-note">{sharedNote}</p> : null}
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
              value="protocol"
              aria-label="Image connection type"
              disabled
            >
              <option value="protocol">Molly service protocol</option>
              <option value="workflow" disabled>
                Workflow server adapter (makes 3D models, not pictures)
              </option>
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
                  ? "http://localhost:8000"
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
              profile?.hasKey
                ? "Key saved ••• — type only to replace it"
                : "Saved on this computer only"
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
                  {m.visionCapable ? " (can see pictures)" : ""}
                </option>
              ))}
            </select>
            <span className="model-field-hint">
              {unreported
                ? UNREPORTED_VISION_NOTE
                : "Only models that accept image input are listed."}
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
            <span className="model-field-hint">
              Fetched from your service when you saved its key.
            </span>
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
            onClick={() => {
              onAddManual(profile, manualModel.trim());
              setManualModel("");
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
            onClick={() => onTest(slot, form())}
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
 * backend. The two generation cards share the generation profiles,
 * told apart by the role saved on the profile; a single saved
 * service can answer for both cards.
 */
export default function ModelsSettings({ onOpenAppearance, onChanged }: Props) {
  const [profiles, setProfiles] = useState<ProfileDto[]>([]);
  const [catalogs, setCatalogs] = useState<Record<string, CatalogModel[]>>({});
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [selected, setSelected] = useState<SlotIds>({ chat: "", image: "", model: "" });
  const [nonce, setNonce] = useState(0);
  const [statusByProfile, setStatusByProfile] = useState<Record<string, string>>({});
  const [testOk, setTestOk] = useState<Record<string, boolean>>({});
  const [exportDir, setExportDir] = useState<ExportDirView | null>(null);
  const [exportDirInput, setExportDirInput] = useState<string | null>(null);
  const [exportDirStatus, setExportDirStatus] = useState("");
  const [budgetInput, setBudgetInput] = useState("");
  const [budgetStatus, setBudgetStatus] = useState("");

  const load = useCallback(async () => {
    try {
      const list = await invoke<ProfileDto[]>("list_profiles");
      setProfiles(list);
      setSelected((prev) => {
        const next = { ...prev };
        const defaults = defaultSlotIds(list);
        (Object.keys(next) as Slot[]).forEach((slot) => {
          const exists =
            next[slot] !== "" && list.some((p) => p.id === next[slot]);
          if (!exists) next[slot] = defaults[slot];
          if (next[slot] === "" && defaults[slot]) next[slot] = defaults[slot];
        });
        return next;
      });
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

  const setStatus = (profileId: string, text: string) =>
    setStatusByProfile((prev) => ({ ...prev, [profileId]: text }));

  const save = async (slot: Slot, form: CardForm) => {
    if (busy) return;
    setBusy(true);
    try {
      const otherSlot: Slot | null =
        slot === "image" ? "model" : slot === "model" ? "image" : null;
      const shared = otherSlot !== null && form.id !== "" && form.id === selected[otherSlot];
      const options: Record<string, unknown> =
        slot === "chat"
          ? { connectionType: form.connectionType }
          : {
              role: shared ? "both" : slot,
              connectionType: slot === "image" ? "protocol" : form.connectionType,
              ...(slot === "model" &&
              form.connectionType === "workflow" &&
              form.workflowPath
                ? { workflowPath: form.workflowPath }
                : {}),
            };
      const adapter =
        slot === "model" && form.connectionType === "workflow" ? "workflow" : "protocol";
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
      setNonce((n) => n + 1);
      onChanged();
      setStatus(
        saved.id,
        slot === "chat"
          ? form.modelId.trim()
            ? `Saved. Molly will chat with ${form.modelId.trim()} on ${saved.label} now.`
            : "Saved. Fetch its models, pick one above, then Save again."
          : "Saved. Use “Test connection” to check that service answers.",
      );
      // Setting an API key (or saving with one already stored)
      // auto-fetches the service's models into the picker above.
      const keySet = Boolean(form.apiKey.trim()) || saved.hasKey;
      if (slot === "chat") {
        try {
          const models = await invoke<CatalogModel[]>("fetch_model_catalog", {
            profileId: saved.id,
          });
          setCatalogs((prev) => ({ ...prev, [saved.id]: models }));
          if (!form.modelId.trim()) {
            setStatus(saved.id, `Saved. ${fetchedCatalogStatus("chat", models)}`);
          }
        } catch (error) {
          setStatus(
            saved.id,
            `Saved, but Molly couldn't fetch its model list: ${String(error)}`,
          );
        }
      } else if (keySet) {
        try {
          const models = await invoke<CatalogModel[]>("fetch_generation_models", {
            profileId: saved.id,
          });
          setCatalogs((prev) => ({ ...prev, [saved.id]: models }));
          if (models.length > 0) {
            setStatus(saved.id, `Saved. ${fetchedCatalogStatus("generation", models)}`);
          }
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
    try {
      await invoke("delete_profile", { profileId: profile.id });
      setSelected((prev) => ({
        chat: prev.chat === profile.id ? "" : prev.chat,
        image: prev.image === profile.id ? "" : prev.image,
        model: prev.model === profile.id ? "" : prev.model,
      }));
      await load();
      setNonce((n) => n + 1);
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
  const test = async (slot: Slot, form: CardForm) => {
    const statusKey = form.id || slot;
    const kind = slot === "chat" ? "chat" : "generation";
    const adapter =
      slot === "model" && form.connectionType === "workflow" ? "workflow" : "protocol";
    setStatus(statusKey, "Checking…");
    try {
      const result = await invoke<ConnectionTestResult>("test_profile", {
        profileId: form.id || null,
        apiKey: form.apiKey.trim() ? form.apiKey : null,
        baseUrl: form.baseUrl,
        kind,
        adapter,
      });
      setTestOk((prev) => ({ ...prev, [statusKey]: result.ok }));
      if (result.ok && result.models.length > 0) {
        setCatalogs((prev) => ({
          ...prev,
          [catalogKeyFor(form.id || null, slot)]: result.models,
        }));
      }
      setStatus(statusKey, connectionTestStatus(result, kind, adapter));
    } catch (error) {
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
      const models = await invoke<CatalogModel[]>(
        slot === "chat" ? "fetch_model_catalog" : "fetch_generation_models",
        {
          profileId: profile.id,
        },
      );
      setCatalogs((prev) => ({ ...prev, [profile.id]: models }));
      setStatus(
        profile.id,
        fetchedCatalogStatus(slot === "chat" ? "chat" : "generation", models),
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
      setStatus(profile.id, `Added “${modelId}”. Pick it above, then Save.`);
    } catch (error) {
      setStatus(profile.id, String(error));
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
    const value = Number.parseInt(budgetInput.trim(), 10);
    try {
      await setTokenBudget(Number.isNaN(value) ? 0 : value);
      setBudgetStatus("Token budget saved.");
    } catch (error) {
      setBudgetStatus(String(error));
    }
  };

  const profileFor = (slot: Slot): ProfileDto | null => {
    const id = selected[slot];
    return profiles.find((p) => p.id === id) ?? null;
  };

  const candidatesFor = (slot: Slot): ProfileDto[] => {
    if (slot === "chat") return profiles.filter((p) => p.kind === "chat");
    if (slot === "image")
      return profiles.filter((p) => p.kind === "generation" && p.adapter !== "workflow");
    return profiles.filter((p) => p.kind === "generation");
  };

  const sharedNote = (slot: Slot): string | null => {
    if (slot === "chat") return null;
    const mine = profileFor(slot);
    const other = profileFor(slot === "image" ? "model" : "image");
    if (mine && other && mine.id === other.id) {
      return slot === "image"
        ? "This same connection also makes 3D models."
        : "This same connection also makes reference pictures.";
    }
    return null;
  };

  const renderCard = (slot: Slot) => {
    const profile = profileFor(slot);
    return (
      <SlotCard
        key={`${slot}-${selected[slot] || "new"}-${nonce}`}
        slot={slot}
        profile={profile}
        candidates={candidatesFor(slot)}
        selectedId={selected[slot]}
        catalog={
          profile
            ? catalogs[profile.id] ?? []
            : catalogs[transientCatalogKey(slot)] ?? []
        }
        busy={busy}
        sharedNote={sharedNote(slot)}
        statusText={profile ? statusByProfile[profile.id] ?? null : statusByProfile[slot] ?? null}
        testOk={profile ? testOk[profile.id] ?? null : testOk[slot] ?? null}
        nonce={nonce}
        onSelectConnection={(id) => {
          setSelected((prev) => ({ ...prev, [slot]: id }));
          if (id === "") {
            setCatalogs((prev) => {
              const next = { ...prev };
              delete next[transientCatalogKey(slot)];
              return next;
            });
          }
          setNonce((n) => n + 1);
        }}
        onSave={save}
        onTest={test}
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
      <p className="settings-intro">
        Molly sends inputs only to the addresses saved here — there is no hosted fallback.
        Anything you type in chat is kept while you set these up.
      </p>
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
  );
}
