import { useState, useEffect, useRef } from "preact/hooks";
import { route } from "preact-router";
import {
  api,
  generatePassword,
  type AppBackupConfig,
  type InstallVariable,
  type StorageVolumeInfo,
  type AppInfo,
} from "../api";
import { PathPicker } from "./path-picker";
import { LogViewer } from "./log-viewer";
import { BackupConfigFields } from "./backup-config-fields";
import { VariableField } from "./variable-field";
import { ContainerStatusCard } from "./container-status-card";

type Step =
  | "pick-path"
  | "variables"
  | "backup"
  | "confirm"
  | "installing"
  | "deploying"
  | "starting";

interface Props {
  appId: string;
  appName: string;
  hasStorage: boolean;
  hasHealthCheck: boolean;
  backupSupported: boolean;
  installVariables: InstallVariable[];
  storageVolumes: StorageVolumeInfo[];
  /** The id of the removed instance this install picks back up, if any. */
  keptId?: string;
  /** Some of the removed instance's storage folders are missing now. */
  keptDataMissing?: boolean;
  onClose: () => void;
  onInstalled: () => void;
}

function computeFirstStep(
  hasStorage: boolean,
  hasVariables: boolean,
  backupSupported: boolean,
): Step {
  if (hasStorage) return "pick-path";
  if (hasVariables) return "variables";
  if (backupSupported) return "backup";
  return "confirm";
}

function nextStep(hasVariables: boolean, backupSupported: boolean, after: "path" | "variables"): Step {
  if (after === "path" && hasVariables) return "variables";
  if (backupSupported) return "backup";
  return "confirm";
}

export function InstallModal({
  appId,
  appName,
  hasStorage,
  hasHealthCheck,
  backupSupported,
  installVariables,
  storageVolumes,
  keptId,
  keptDataMissing,
  onClose,
  onInstalled,
}: Props) {
  const hasVars = installVariables.length > 0;
  const [step, setStep] = useState<Step>(
    computeFirstStep(hasStorage, hasVars, backupSupported),
  );
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [defaultStoragePath, setDefaultStoragePath] = useState<string | null>(null);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [volumePaths, setVolumePaths] = useState<Record<string, string>>({});
  const [browsingVolume, setBrowsingVolume] = useState<string | null>(null);

  useEffect(() => {
    api.globalConfig().then((cfg) => {
      setDefaultStoragePath(cfg.default_storage_path || "/");
    }).catch(() => setDefaultStoragePath("/"));
  }, []);
  const [variables, setVariables] = useState<Record<string, string>>(() => {
    const init: Record<string, string> = {};
    for (const v of installVariables) {
      init[v.key] = v.input_type === "password" ? generatePassword(32) : (v.default ?? "");
    }
    return init;
  });
  const [displayName, setDisplayName] = useState(appName);
  const [backupConfig, setBackupConfig] = useState<AppBackupConfig>({
    enabled: false,
    local: [],
    remote: [],
  });
  const [error, setError] = useState<string | null>(null);
  const [deployLines, setDeployLines] = useState<string[]>([]);
  const [liveApp, setLiveApp] = useState<AppInfo | null>(null);
  const [instanceId, setInstanceId] = useState<string | null>(null);
  const pollRef = useRef<ReturnType<typeof setInterval> | null>(null);
  const logEndRef = useRef<HTMLDivElement>(null);

  const afterPath = nextStep(hasVars, backupSupported, "path");
  const afterVariables = nextStep(hasVars, backupSupported, "variables");

  // Auto-scroll deploy log
  useEffect(() => {
    logEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [deployLines]);

  // Poll app status while in "starting" step
  useEffect(() => {
    if (step !== "starting" || !instanceId) return;

    const poll = () => {
      api
        .apps()
        .then((all) => {
          const svc = all.find((s) => s.id === instanceId);
          if (svc) setLiveApp(svc);
        })
        .catch((e) => console.warn("Failed to poll app status:", e));
    };

    poll();
    pollRef.current = setInterval(poll, 1000);
    return () => {
      if (pollRef.current) clearInterval(pollRef.current);
    };
  }, [step, instanceId]);

  const variablesValid = installVariables.every((v) => {
    const val = (variables[v.key] ?? "").trim();
    if (v.required && val === "") return false;
    if (v.input_type === "email" && val && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(val)) return false;
    return true;
  });

  const handleInstall = async () => {
    setStep("installing");
    setError(null);
    try {
      const body: {
        storage_path?: string;
        variables?: Record<string, string>;
        display_name?: string;
      } = {};
      if (selectedPath) body.storage_path = selectedPath;
      if (hasVars) body.variables = variables;
      if (displayName.trim() && displayName.trim() !== appName) {
        body.display_name = displayName.trim();
      }

      const result = await api.installApp(appId, body);
      const id = result.message
        .replace("App ", "")
        .replace(" installed", "");
      setInstanceId(id);

      // Apply per-volume storage overrides if any were set
      if (Object.keys(volumePaths).length > 0) {
        try {
          await api.updateStorage(id, volumePaths);
        } catch {
          // Non-fatal
        }
      }

      if (backupConfig.local.length > 0 || backupConfig.remote.length > 0) {
        try {
          // Reinstalling a removed app brings back the backup jobs it kept;
          // replacing them could orphan snapshots in a custom destination.
          const kept = await api.getAppBackup(id).catch(() => null);
          if (!kept?.enabled) await api.updateAppBackup(id, backupConfig);
        } catch {
          // Non-fatal
        }
      }

      onInstalled();

      // Connect to deploy WebSocket
      setStep("deploying");
      setDeployLines([]);
      const wsProtocol =
        window.location.protocol === "https:" ? "wss:" : "ws:";
      const ws = new WebSocket(
        `${wsProtocol}//${window.location.host}/api/apps/${id}/deploy`,
      );

      ws.onmessage = (event) => {
        const line = event.data;
        if (line === "__DONE__") {
          ws.close();
          setStep("starting");
          return;
        }
        setDeployLines((prev) => [...prev, line]);
      };

      ws.onerror = () => {
        setDeployLines((prev) => [...prev, "Connection error"]);
      };

      ws.onclose = () => {
        setStep((s) => (s === "deploying" ? "starting" : s));
      };
    } catch (e) {
      setError(e instanceof Error ? e.message : "Install failed");
      setStep("confirm");
    }
  };

  const containers = liveApp?.containers ?? [];
  const ready = liveApp?.ready ?? false;
  const crashing = liveApp?.status === "crashing";
  const healthChecking = liveApp?.status === "health_checking";

  const startingTitle = (() => {
    if (ready) return "Ready!";
    if (crashing) return "Failed to start";
    if (healthChecking) return "Initializing...";
    return "Starting...";
  })();

  const stepTitles: Record<Step, string> = {
    "pick-path": "App data location",
    variables: "Configure app",
    backup: "Set up backups?",
    confirm: "Confirm Install",
    installing: "Configuring...",
    deploying: "Deploying...",
    starting: startingTitle,
  };

  return (
    <div
      class="fixed inset-0 bg-black/60 flex items-center justify-center z-50 p-4"
      onClick={onClose}
    >
      <div
        class="bg-gray-900 rounded-xl max-w-lg w-full p-6 max-h-[80vh] overflow-y-auto"
        onClick={(e: Event) => e.stopPropagation()}
      >
        <div class="flex items-center justify-between mb-4">
          <h2 class="text-lg font-bold text-gray-100">{stepTitles[step]}</h2>
          {step !== "installing" && (
            <button
              class="text-gray-500 hover:text-gray-300 text-xl"
              onClick={onClose}
            >
              &times;
            </button>
          )}
        </div>

        {keptId && !["installing", "deploying", "starting"].includes(step) && (
          <div class="mb-4 p-3 rounded-lg bg-amber-500/10 border border-amber-500/30 text-sm text-amber-200">
            {keptDataMissing ? (
              <p>
                MyGround kept {appName}'s passwords and backup jobs when it was
                removed, but some of its data folders are missing now, so it
                comes back without what they held. To start fresh instead,
                forget them on its page first.
              </p>
            ) : (
              <p>
                MyGround kept {appName}'s data, passwords and backup jobs when it
                was removed, and installing it again picks them back up. To start
                fresh instead, forget them on its page first.
              </p>
            )}
            <button
              type="button"
              class="mt-2 text-amber-300 hover:text-amber-100 underline"
              onClick={() => {
                onClose();
                route(`/app/${keptId}`);
              }}
            >
              Forget its data first
            </button>
          </div>
        )}

        {/* Step: Path picker */}
        {step === "pick-path" && (() => {
          const allVolumesSet = storageVolumes.length > 1 && storageVolumes.every((v) => volumePaths[v.name]);
          return (
          <div class="space-y-3">
            <p class="text-sm text-gray-400">
              Choose where app configuration and internal data will be stored.
              This is not for user files like media or downloads.
            </p>
            <div class={allVolumesSet ? "opacity-40 pointer-events-none" : ""}>
            {defaultStoragePath === null ? (
              <p class="text-gray-500 text-sm">Loading...</p>
            ) : (
              <PathPicker
                initialPath={`${defaultStoragePath}/${appId}`}
                onSelect={(path) => {
                  setSelectedPath(path);
                  setStep(afterPath);
                }}
                onCancel={() => {
                  setSelectedPath(null);
                  setStep(afterPath);
                }}
              />
            )}
            </div>
            {storageVolumes.length > 1 && (() => {
              const basePath = selectedPath || defaultStoragePath || "~/.myground/apps";
              const resolveVolDefault = (volName: string) =>
                storageVolumes.length <= 1
                  ? `${basePath}/${appId}/`
                  : `${basePath}/${appId}/${volName}/`;
              const allVolumesSet = storageVolumes.every((v) => volumePaths[v.name]);
              return (
                <div class="pt-2 border-t border-gray-800">
                  <button
                    type="button"
                    class="text-xs text-gray-500 hover:text-gray-300"
                    onClick={() => setShowAdvanced(!showAdvanced)}
                  >
                    {showAdvanced ? "Hide" : "Advanced"}: per-volume paths
                  </button>
                  {showAdvanced && (
                    <div class="mt-3 space-y-3">
                      {allVolumesSet && (
                        <p class="text-xs text-amber-400">
                          All volume paths are set — the main storage path above will be ignored.
                        </p>
                      )}
                      <p class="text-xs text-gray-500">
                        Override individual volume paths for migration or multi-disk setups.
                      </p>
                      {storageVolumes.map((vol) => {
                        const isBrowsing = browsingVolume === vol.name;
                        return (
                          <div key={vol.name} class="bg-gray-800 rounded-lg p-3">
                            <p class="text-xs text-gray-400 mb-1">{vol.description}</p>
                            {isBrowsing ? (
                              <PathPicker
                                initialPath={volumePaths[vol.name] || resolveVolDefault(vol.name)}
                                onSelect={(path) => {
                                  setBrowsingVolume(null);
                                  setVolumePaths((prev) => ({ ...prev, [vol.name]: path }));
                                }}
                                onCancel={() => setBrowsingVolume(null)}
                              />
                            ) : (
                              <div class="flex items-center gap-2">
                                <p class="text-xs font-mono text-gray-300 truncate flex-1">
                                  {volumePaths[vol.name] || resolveVolDefault(vol.name)}
                                </p>
                                <button
                                  type="button"
                                  class="px-2 py-1 text-xs bg-gray-700 hover:bg-gray-600 text-gray-300 rounded shrink-0"
                                  onClick={() => setBrowsingVolume(vol.name)}
                                >
                                  Change
                                </button>
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              );
            })()}
            {allVolumesSet && (
              <div class="flex gap-3 pt-2">
                <button
                  class="px-4 py-2 bg-blue-600 hover:bg-blue-500 text-white text-sm rounded"
                  onClick={() => setStep(afterPath)}
                >
                  Next
                </button>
              </div>
            )}
          </div>
          );
        })()}

        {/* Step: Install variables */}
        {step === "variables" && (
          <div class="space-y-4">
            {installVariables.map((v) => (
              <VariableField
                key={v.key}
                variable={v}
                value={variables[v.key] ?? ""}
                onChange={(key, val) =>
                  setVariables((prev) => ({ ...prev, [key]: val }))
                }
              />
            ))}
            <div class="flex gap-3 pt-2">
              <button
                class="px-4 py-2 bg-blue-600 hover:bg-blue-500 text-white text-sm rounded disabled:opacity-50"
                onClick={() => setStep(afterVariables)}
                disabled={!variablesValid}
              >
                Next
              </button>
            </div>
          </div>
        )}

        {/* Step: Backup config */}
        {step === "backup" && (
          <div class="space-y-4">
            <p class="text-sm text-gray-400">
              You can configure backups now or later from the app detail
              page.
            </p>
            <BackupConfigFields
              config={backupConfig}
              onChange={setBackupConfig}
            />
            <div class="flex gap-3 pt-2">
              <button
                class="px-4 py-2 bg-blue-600 hover:bg-blue-500 text-white text-sm rounded"
                onClick={() => setStep("confirm")}
              >
                {backupConfig.local.length > 0 || backupConfig.remote.length > 0 ? "Next" : "Skip"}
              </button>
            </div>
          </div>
        )}

        {/* Step: Confirm */}
        {step === "confirm" && (
          <div>
            <div class="space-y-3 text-sm text-gray-300 mb-4">
              <div>
                <label class="text-xs text-gray-500 block mb-1">Name</label>
                <input
                  type="text"
                  value={displayName}
                  onInput={(e) =>
                    setDisplayName((e.target as HTMLInputElement).value)
                  }
                  class="w-full bg-gray-800 border border-gray-700 rounded px-3 py-1.5 text-sm text-gray-200"
                  placeholder={appName}
                />
              </div>
              {hasStorage && (
                <div>
                  <p>
                    Storage:{" "}
                    <span class="font-mono text-gray-100 break-all">
                      {selectedPath ?? "Default"}
                    </span>
                  </p>
                  {Object.entries(volumePaths).map(([name, path]) => {
                    const vol = storageVolumes.find((v) => v.name === name);
                    return (
                      <p key={name} class="text-xs text-gray-500 ml-2">
                        {vol?.description || name}:{" "}
                        <span class="font-mono text-gray-400">{path}</span>
                      </p>
                    );
                  })}
                </div>
              )}
              {hasVars && (
                <div>
                  {installVariables.map((v) => (
                    <p key={v.key}>
                      {v.label}:{" "}
                      <span class="font-mono text-gray-100 break-all">
                        {v.input_type === "password"
                          ? "\u2022".repeat(8)
                          : variables[v.key] || v.default || ""}
                      </span>
                    </p>
                  ))}
                </div>
              )}
              {backupSupported && (
                <p>
                  Backups:{" "}
                  <span class="text-gray-100">
                    {backupConfig.local.length > 0 || backupConfig.remote.length > 0
                      ? [
                          backupConfig.local.length > 0 && `${backupConfig.local.length} Local`,
                          backupConfig.remote.length > 0 && `${backupConfig.remote.length} S3`,
                        ]
                          .filter(Boolean)
                          .join(" + ")
                      : "None"}
                  </span>
                </p>
              )}
            </div>
            {error && <p class="text-red-400 text-sm mb-3">{error}</p>}
            <div class="flex gap-3">
              <button
                class="px-4 py-2 bg-blue-600 hover:bg-blue-500 text-white rounded"
                onClick={handleInstall}
              >
                Install
              </button>
              <button
                class="px-4 py-2 bg-gray-700 hover:bg-gray-600 text-gray-300 rounded"
                onClick={onClose}
              >
                Cancel
              </button>
            </div>
          </div>
        )}

        {/* Configuring: setup API call in flight */}
        {step === "installing" && (
          <div class="text-center py-4">
            <p class="text-gray-300">Configuring {appName}...</p>
          </div>
        )}

        {/* Deploying: streaming docker compose output */}
        {step === "deploying" && (
          <div class="space-y-3">
            <div class="bg-gray-950 rounded-lg p-3 max-h-60 overflow-y-auto font-mono text-xs text-gray-400">
              {deployLines.map((line, i) => (
                <div
                  key={i}
                  class={
                    line.startsWith("Pulling") || line.startsWith("Starting")
                      ? "text-blue-400 font-semibold mt-1"
                      : line.startsWith("Error")
                        ? "text-red-400"
                        : ""
                  }
                >
                  {line}
                </div>
              ))}
              <div ref={logEndRef} />
            </div>
            <button
              class="px-4 py-2 bg-gray-700 hover:bg-gray-600 text-gray-300 text-sm rounded"
              onClick={onClose}
            >
              Close
            </button>
          </div>
        )}

        {/* Starting: live container status + logs if crashing */}
        {step === "starting" && (
          <div class="space-y-4">
            <div class="space-y-2">
              {containers.length === 0 && (
                <p class="text-gray-500 text-sm">
                  Waiting for containers...
                </p>
              )}
              {containers.map((c) => (
                <ContainerStatusCard key={c.name} container={c} />
              ))}
            </div>

            {healthChecking && !crashing && (
              <p class="text-sm text-cyan-400">
                App is initializing — this can take a few minutes for complex apps.
              </p>
            )}

            {crashing && (
              <p class="text-sm text-red-400">
                App failed to start. Check logs below for details.
              </p>
            )}
            {crashing && liveApp?.status_detail && (
              <p class="text-xs text-red-300">{liveApp.status_detail}</p>
            )}

            {instanceId && containers.length > 0 && (
              <LogViewer appId={instanceId} />
            )}

            <button
              class="px-4 py-2 bg-gray-700 hover:bg-gray-600 text-gray-300 rounded"
              onClick={onClose}
            >
              Close
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
