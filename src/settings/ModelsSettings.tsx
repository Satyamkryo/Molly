import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

export interface ProfileDto {
  id: string;
  label: string;
  kind: string;
  baseUrl: string;
  modelId: string | null;
  adapter: string;
  optionsJson: string;
  hasKey: boolean;
  createdAtMs: number;
  updatedAtMs: number;
}

export interface CatalogModel {
  profileId: string;
  modelId: string;
  visionCapable: boolean;
  source: string;
}

interface ServiceCapabilities {
  protocol: string;
  inputs: string[];
  outputs: string[];
  supportsEdit: boolean;
  reportsProgress: boolean;
}

interface ConnectionTestResult {
  ok: boolean;
  message: string;
}

interface Props {
  onBack: () => void;
  onChanged: () => void;
}

function workflowPathOf(profile: ProfileDto): string {
  try {
    const parsed = JSON.parse(profile.optionsJson || "{}") as Record<string, unknown>;
    return typeof parsed.workflowPath === "string" ? parsed.workflowPath : "";
  } catch {
    return "";
  }
}

function kindLabel(kind: string): string {
  return kind === "generation" ? "Generation service" : "Chat model";
}

export default function ModelsSettings({ onBack, onChanged }: Props) {
  const [profiles, setProfiles] = useState<ProfileDto[]>([]);
  const [catalogs, setCatalogs] = useState<Record<string, CatalogModel[]>>({});
  const [status, setStatus] = useState(
    "Save a connection here, and Molly will send inputs only to that address. \
     There is no hosted fallback.",
  );
  const [busy, setBusy] = useState(false);

  // Form state. editingId null means a new connection.
  const [editingId, setEditingId] = useState<string | null>(null);
  const [label, setLabel] = useState("");
  const [kind, setKind] = useState("chat");
  const [baseUrl, setBaseUrl] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [modelId, setModelId] = useState("");
  const [adapter, setAdapter] = useState("protocol");
  const [workflowPath, setWorkflowPath] = useState("");

  const [manualModel, setManualModel] = useState<Record<string, string>>({});
  const [testMessages, setTestMessages] = useState<Record<string, string>>({});
  const [capsMessages, setCapsMessages] = useState<Record<string, string>>({});

  const load = useCallback(async () => {
    try {
      const list = await invoke<ProfileDto[]>("list_profiles");
      setProfiles(list);
      const entries = await Promise.all(
        list
          .filter((p) => p.kind === "chat")
          .map(async (p) => {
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
    } catch {
      setStatus("Open Molly in its app window to manage connections here.");
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const resetForm = () => {
    setEditingId(null);
    setLabel("");
    setKind("chat");
    setBaseUrl("");
    setApiKey("");
    setModelId("");
    setAdapter("protocol");
    setWorkflowPath("");
  };

  const startEdit = (profile: ProfileDto) => {
    setEditingId(profile.id);
    setLabel(profile.label);
    setKind(profile.kind);
    setBaseUrl(profile.baseUrl);
    setApiKey("");
    setModelId(profile.modelId ?? "");
    setAdapter(profile.adapter || "protocol");
    setWorkflowPath(workflowPathOf(profile));
    setStatus(
      "Editing this connection. Changing only the address keeps its key, \
       model and catalog exactly as they are.",
    );
  };

  const save = async () => {
    if (busy) return;
    setBusy(true);
    try {
      const saved = await invoke<ProfileDto>("save_profile", {
        input: {
          id: editingId,
          label: label.trim(),
          kind,
          baseUrl: baseUrl.trim(),
          modelId: modelId.trim() ? modelId.trim() : null,
          adapter: kind === "generation" ? adapter : "protocol",
          optionsJson:
            kind === "generation" && adapter === "workflow" && workflowPath.trim()
              ? JSON.stringify({ workflowPath: workflowPath.trim() })
              : "",
          apiKey,
        },
      });
      setApiKey("");
      setEditingId(saved.id);
      await load();
      onChanged();
      if (saved.kind === "chat") {
        try {
          const models = await invoke<CatalogModel[]>("fetch_model_catalog", {
            profileId: saved.id,
          });
          setCatalogs((prev) => ({ ...prev, [saved.id]: models }));
          setStatus(
            models.length > 0
              ? `Saved. Molly found ${models.length} model(s) that can see pictures — pick one below.`
              : "Saved. That service listed no picture-capable models Molly can use; you can add one by hand below.",
          );
        } catch (error) {
          setStatus(`Saved, but Molly couldn't list its models: ${String(error)}`);
        }
      } else {
        setStatus("Saved. Use “Test connection” to check that service answers.");
      }
    } catch (error) {
      setStatus(String(error));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (profile: ProfileDto) => {
    if (busy) return;
    setBusy(true);
    try {
      await invoke("delete_profile", { profileId: profile.id });
      if (editingId === profile.id) resetForm();
      await load();
      onChanged();
      setStatus(`Removed “${profile.label}”. Its saved key was removed too.`);
    } catch (error) {
      setStatus(String(error));
    } finally {
      setBusy(false);
    }
  };

  const test = async (profile: ProfileDto) => {
    setTestMessages((prev) => ({ ...prev, [profile.id]: "Checking…" }));
    try {
      const result = await invoke<ConnectionTestResult>("test_profile", {
        profileId: profile.id,
      });
      setTestMessages((prev) => ({ ...prev, [profile.id]: result.message }));
    } catch (error) {
      setTestMessages((prev) => ({ ...prev, [profile.id]: String(error) }));
    }
  };

  const whatItTakes = async (profile: ProfileDto) => {
    try {
      const caps = await invoke<ServiceCapabilities>("service_capabilities", {
        profileId: profile.id,
      });
      const takes: string[] = [];
      if (caps.inputs.includes("text")) takes.push("a written description");
      if (caps.inputs.includes("image")) takes.push("a reference picture");
      const message =
        takes.length > 0
          ? `That service takes ${takes.join(" or ")} and returns ${caps.outputs.join(", ") || "files"}.`
          : "That service doesn't say whether it takes a description or a picture yet.";
      setCapsMessages((prev) => ({ ...prev, [profile.id]: message }));
    } catch (error) {
      setCapsMessages((prev) => ({ ...prev, [profile.id]: String(error) }));
    }
  };

  const fetchModels = async (profile: ProfileDto) => {
    try {
      const models = await invoke<CatalogModel[]>("fetch_model_catalog", {
        profileId: profile.id,
      });
      setCatalogs((prev) => ({ ...prev, [profile.id]: models }));
      setStatus(
        models.length > 0
          ? `Found ${models.length} picture-capable model(s) for “${profile.label}”.`
          : `“${profile.label}” listed no picture-capable models Molly can use. You can add one by hand.`,
      );
    } catch (error) {
      setStatus(String(error));
    }
  };

  const addManual = async (profile: ProfileDto) => {
    const model = (manualModel[profile.id] ?? "").trim();
    if (!model || busy) return;
    setBusy(true);
    try {
      await invoke("add_manual_model", { profileId: profile.id, modelId: model });
      setManualModel((prev) => ({ ...prev, [profile.id]: "" }));
      const models = await invoke<CatalogModel[]>("list_model_catalog", {
        profileId: profile.id,
      });
      setCatalogs((prev) => ({ ...prev, [profile.id]: models }));
      setStatus(`Added “${model}” to ${profile.label}'s models.`);
    } catch (error) {
      setStatus(String(error));
    } finally {
      setBusy(false);
    }
  };

  const chooseModel = async (profile: ProfileDto, chosen: string) => {
    try {
      await invoke<ProfileDto>("save_profile", {
        input: {
          id: profile.id,
          label: profile.label,
          kind: profile.kind,
          baseUrl: profile.baseUrl,
          modelId: chosen || null,
          adapter: profile.adapter,
          optionsJson: profile.optionsJson,
          apiKey: "",
        },
      });
      await load();
      onChanged();
      setStatus(
        chosen
          ? `Molly will chat with “${profile.label}” using ${chosen}.`
          : `No model chosen for “${profile.label}” yet.`,
      );
    } catch (error) {
      setStatus(String(error));
    }
  };

  const editingProfile = profiles.find((p) => p.id === editingId);
  const keyPlaceholder = editingProfile?.hasKey
    ? "Key saved ••• — type only to replace it"
    : "Paste the key (kept securely on this PC, never in Molly's files)";

  return (
    <div className="settings" aria-label="Settings, Models">
      <div className="row">
        <h2 className="settings-title">Settings → Models</h2>
        <button type="button" onClick={onBack}>
          Back to chat
        </button>
      </div>
      <p className="subtitle">
        Connect the chat model and the service that makes your models. Molly sends
        inputs only to the addresses saved here — there is no hosted fallback.
      </p>

      <div className="field">
        <label htmlFor="profile-label">Name</label>
        <input
          id="profile-label"
          value={label}
          onChange={(e) => setLabel(e.target.value)}
          placeholder="My chat service"
          aria-label="Connection name"
        />
        <label htmlFor="profile-kind">Kind</label>
        <select
          id="profile-kind"
          value={kind}
          onChange={(e) => setKind(e.target.value)}
          aria-label="Connection kind"
        >
          <option value="chat">Chat model</option>
          <option value="generation">Generation service</option>
        </select>
        <label htmlFor="profile-url">Service address</label>
        <input
          id="profile-url"
          value={baseUrl}
          onChange={(e) => setBaseUrl(e.target.value)}
          placeholder={
            kind === "chat" ? "http://localhost:1234/v1" : "http://localhost:8000"
          }
          aria-label="Service address"
        />
        {kind === "generation" ? (
          <>
            <label htmlFor="profile-adapter">How Molly talks to it</label>
            <select
              id="profile-adapter"
              value={adapter}
              onChange={(e) => setAdapter(e.target.value)}
              aria-label="Generation adapter"
            >
              <option value="protocol">Direct service (Molly protocol)</option>
              <option value="workflow">Workflow-server adapter</option>
            </select>
          </>
        ) : null}
        {kind === "generation" && adapter === "workflow" ? (
          <>
            <label htmlFor="profile-workflow">Workflow file (optional)</label>
            <input
              id="profile-workflow"
              value={workflowPath}
              onChange={(e) => setWorkflowPath(e.target.value)}
              placeholder="Leave empty for the bundled example workflow"
              aria-label="Workflow file path"
            />
          </>
        ) : null}
        <label htmlFor="profile-key">API key</label>
        <input
          id="profile-key"
          type="password"
          autoComplete="off"
          value={apiKey}
          onChange={(e) => setApiKey(e.target.value)}
          placeholder={keyPlaceholder}
          aria-label="API key"
        />
        {kind === "chat" ? (
          <>
            <label htmlFor="profile-model">Model name</label>
            <input
              id="profile-model"
              value={modelId}
              onChange={(e) => setModelId(e.target.value)}
              placeholder="Pick from the list below after saving, or type it here"
              aria-label="Model name"
            />
          </>
        ) : null}
        <div className="row">
          <button
            type="button"
            className="primary"
            onClick={() => void save()}
            disabled={busy || !label.trim() || !baseUrl.trim()}
          >
            {editingId ? "Save changes" : "Save connection"}
          </button>
          {editingId ? (
            <button type="button" onClick={resetForm} disabled={busy}>
              New connection
            </button>
          ) : null}
        </div>
      </div>

      <div className="profile-list" aria-label="Saved connections">
        {profiles.length === 0 ? (
          <p className="subtitle">
            Nothing connected yet. Add your chat model above, then a generation
            service when you have one running.
          </p>
        ) : null}
        {profiles.map((profile) => (
          <div key={profile.id} className="profile-card">
            <div className="asset-name">{profile.label}</div>
            <p className="subtitle">{kindLabel(profile.kind)}</p>
            <p className="subtitle">
              {profile.kind === "chat" ? "Chat inputs go to" : "Generation inputs go to"}{" "}
              {profile.baseUrl}
            </p>
            <p className="subtitle">
              {profile.hasKey ? "Key saved •••" : "No key saved"}
              {profile.modelId ? ` · ${profile.modelId}` : ""}
            </p>
            {testMessages[profile.id] ? (
              <p className="subtitle">{testMessages[profile.id]}</p>
            ) : null}
            {capsMessages[profile.id] ? (
              <p className="subtitle">{capsMessages[profile.id]}</p>
            ) : null}
            <div className="row">
              <button type="button" onClick={() => void test(profile)}>
                Test connection
              </button>
              <button type="button" onClick={() => startEdit(profile)}>
                Edit / replace address
              </button>
              <button
                type="button"
                onClick={() => void remove(profile)}
                disabled={busy}
              >
                Delete
              </button>
            </div>
            {profile.kind === "chat" ? (
              <div className="field">
                <div className="row">
                  <button
                    type="button"
                    onClick={() => void fetchModels(profile)}
                    disabled={busy}
                  >
                    Fetch models
                  </button>
                  {(catalogs[profile.id] ?? []).length > 0 ? (
                    <select
                      value={profile.modelId ?? ""}
                      onChange={(e) => void chooseModel(profile, e.target.value)}
                      aria-label={`Choose a model for ${profile.label}`}
                    >
                      <option value="">Choose a model…</option>
                      {(catalogs[profile.id] ?? []).map((model) => (
                        <option key={model.modelId} value={model.modelId}>
                          {model.modelId}
                        </option>
                      ))}
                    </select>
                  ) : null}
                </div>
                <div className="row">
                  <input
                    value={manualModel[profile.id] ?? ""}
                    onChange={(e) =>
                      setManualModel((prev) => ({ ...prev, [profile.id]: e.target.value }))
                    }
                    placeholder="Add a model by hand"
                    aria-label={`Add a model to ${profile.label} by hand`}
                  />
                  <button
                    type="button"
                    onClick={() => void addManual(profile)}
                    disabled={busy || !(manualModel[profile.id] ?? "").trim()}
                  >
                    Add model
                  </button>
                </div>
                {(catalogs[profile.id] ?? []).length > 0 ? (
                  <p className="subtitle">
                    Picture-capable models Molly can use:{" "}
                    {(catalogs[profile.id] ?? []).map((m) => m.modelId).join(", ")}
                  </p>
                ) : null}
              </div>
            ) : (
              <div className="row">
                <button type="button" onClick={() => void whatItTakes(profile)}>
                  What it takes
                </button>
              </div>
            )}
          </div>
        ))}
      </div>

      <p className="statusline" role="status">
        {status}
      </p>
    </div>
  );
}
