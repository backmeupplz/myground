import { useState, useCallback, useRef, useEffect } from "preact/hooks";
import { api, type TailscaleStatus } from "../api";
import { usePolling } from "../hooks/use-polling";
import { TailscaleGuide } from "../components/tailscale-guide";
import { HostnameEditor } from "../components/hostname-editor";

function authKeyError(provider: string, key: string) {
  return provider === "tailscale" && key && !key.startsWith("tskey-auth-")
    ? "That doesn't look like a Tailscale auth key. It should start with \"tskey-auth-\"."
    : "";
}

export function Tailscale(_props: { path?: string }) {
  const fetcher = useCallback(() => api.tailscaleStatus(), []);
  const [status, loading, refetch] = usePolling<TailscaleStatus>(fetcher, 10000);
  const [authKey, setAuthKey] = useState("");
  const [newKey, setNewKey] = useState("");
  const [replacingKey, setReplacingKey] = useState(false);
  const [keyNotice, setKeyNotice] = useState("");
  const [provider, setProvider] = useState<"tailscale" | "headscale">("tailscale");
  const [loginServer, setLoginServer] = useState("");
  const [saving, setSaving] = useState(false);
  const [savingPihole, setSavingPihole] = useState(false);
  const [piholeAction, setPiholeAction] = useState<"enable" | "disable">("enable");
  const [piholeLines, setPiholeLines] = useState<string[]>([]);
  const [refreshing, setRefreshing] = useState(false);
  const [toggling, setToggling] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [editingExitHostname, setEditingExitHostname] = useState(false);
  const [savingExitHostname, setSavingExitHostname] = useState(false);
  const [savingSsh, setSavingSsh] = useState(false);
  const piholeLogRef = useRef<HTMLDivElement>(null);

  const handleSave = async () => {
    setError("");
    const key = authKey.trim();
    if (authKeyError(provider, key)) {
      setError(authKeyError(provider, key));
      return;
    }
    if (provider === "headscale" && !/^https:\/\/[^/]+\/?$/.test(loginServer.trim())) {
      setError("Enter the HTTPS origin of your Headscale server, for example https://vpn.example.com.");
      return;
    }
    setSaving(true);
    try {
      await api.saveTailscaleConfig({
        enabled: true,
        provider,
        login_server: provider === "headscale" ? loginServer.trim() : undefined,
        auth_key: key || undefined,
      });
      setAuthKey("");
      refetch();
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : "Failed to save");
    } finally {
      setSaving(false);
    }
  };

  const handleReplaceKey = async () => {
    const key = newKey.trim();
    const invalid = authKeyError(status?.provider ?? "tailscale", key);
    setError(invalid);
    setKeyNotice("");
    if (invalid) return;
    setReplacingKey(true);
    try {
      await api.saveTailscaleConfig({ enabled: true, auth_key: key });
      setNewKey("");
      setKeyNotice("Key replaced. New apps will use it, and apps stuck on the old key were restarted with it.");
      refetch();
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : "Failed to replace the auth key");
    } finally {
      setReplacingKey(false);
    }
  };

  const handleDisable = async () => {
    setError("");
    setSaving(true);
    try {
      await api.saveTailscaleConfig({ enabled: false });
      refetch();
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : "Failed to disable");
    } finally {
      setSaving(false);
    }
  };

  const handleRefresh = async () => {
    setRefreshing(true);
    try {
      await api.tailscaleRefresh();
      refetch();
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : "Refresh failed");
    } finally {
      setRefreshing(false);
    }
  };

  const handleToggle = async (appId: string, currentlyDisabled: boolean) => {
    setToggling(appId);
    try {
      await api.toggleAppTailscale(appId, !currentlyDisabled);
      refetch();
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : "Toggle failed");
    } finally {
      setToggling(null);
    }
  };

  useEffect(() => {
    const el = piholeLogRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [piholeLines]);

  if (loading) {
    return (
      <div class="flex-1 flex items-center justify-center">
        <p class="text-gray-500">Loading...</p>
      </div>
    );
  }

  return (
    <div class="flex-1 px-3 sm:px-6 py-4 sm:py-6 max-w-4xl mx-auto w-full space-y-4 sm:space-y-6">
      <h1 class="text-xl font-bold">Private Network</h1>
      <p class="text-gray-400">
        Choose Tailscale or your own Headscale control server. Each app gets a
        dedicated private-network identity and a MagicDNS hostname.
      </p>

      {/* Status */}
      <section class="bg-gray-900 rounded-lg p-5 space-y-3">
        <h2 class="text-sm font-medium text-gray-400 uppercase tracking-wider">
          Status
        </h2>
        <div class="flex items-center gap-4 text-sm flex-wrap">
          <span class="text-gray-300">
            Provider:{" "}
            <span
              class={
                status?.enabled ? "text-green-400" : "text-gray-500"
              }
            >
              {status?.enabled
                ? status.provider === "headscale" ? "Headscale" : "Tailscale"
                : "Disabled"}
            </span>
          </span>
          {status?.enabled && (
            <span class="text-gray-300">
              Exit Node:{" "}
              <span
                class={
                  status?.exit_node_running ? "text-green-400" : "text-yellow-400"
                }
              >
                {status?.exit_node_running ? "Running" : "Stopped"}
              </span>
            </span>
          )}
          {status?.enabled && status?.pihole_installed && (
            <span class="text-gray-300">
              Pi-hole DNS:{" "}
              <span class={status?.pihole_dns ? "text-green-400" : "text-gray-500"}>
                {status?.pihole_dns ? "Active" : "Inactive"}
              </span>
            </span>
          )}
          {status?.tailnet && (
            <span class="text-gray-300">
              Tailnet:{" "}
              <span class="text-gray-100 font-mono">{status.tailnet}</span>
            </span>
          )}
          {status?.enabled && status.provider === "headscale" && status.login_server && (
            <span class="text-gray-300">
              Control server:{" "}
              <span class="text-gray-100 font-mono">{status.login_server}</span>
            </span>
          )}
        </div>
        {status?.enabled && status?.exit_node_running && (
          <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 py-2 px-3 bg-gray-800 rounded">
            <div class="flex items-center gap-2 min-w-0">
              <span class="text-sm text-gray-300">Exit node hostname:</span>
              <HostnameEditor
                hostname={status.exit_hostname || "myground"}
                editing={editingExitHostname}
                saving={savingExitHostname}
                onStartEdit={() => setEditingExitHostname(true)}
                onCancel={() => setEditingExitHostname(false)}
                onSave={async (name) => {
                  if (!name) return;
                  setSavingExitHostname(true);
                  try {
                    await api.saveTailscaleConfig({
                      enabled: true,
                      exit_hostname: name,
                    });
                    setEditingExitHostname(false);
                    refetch();
                  } catch (err: unknown) {
                    setError(err instanceof Error ? err.message : "Failed to save");
                  } finally {
                    setSavingExitHostname(false);
                  }
                }}
              />
            </div>
          </div>
        )}
      </section>

      {/* Refused auth key banner */}
      {status?.enabled && status.apps.some((a) => a.auth_key_rejected) && (
        <section class="bg-red-900/20 border border-red-500/30 rounded-lg p-4 flex gap-3">
          <span class="text-red-400 shrink-0 text-lg">&#9888;</span>
          <div>
            <p class="text-sm font-medium text-red-300">
              {status.provider === "headscale" ? "Headscale" : "Tailscale"} refused the auth key
            </p>
            <p class="text-xs text-gray-400 mt-1">
              {status.apps.filter((a) => a.auth_key_rejected).map((a) => a.app_id).join(", ")}{" "}
              can't join the private network because the auth key has expired or was revoked
              {status.provider === "tailscale" && " (Tailscale auth keys last 90 days at most)"}.
              Paste a new reusable key under Auth key below and these apps will reconnect.
            </p>
          </div>
        </section>
      )}

      {/* HTTPS not enabled banner */}
      {status?.provider === "tailscale" && status?.exit_node_running && status?.https_enabled === false && (
        <section class="bg-red-900/20 border border-red-500/30 rounded-lg p-4 flex gap-3">
          <span class="text-red-400 shrink-0 text-lg">&#9888;</span>
          <div>
            <p class="text-sm font-medium text-red-300">
              HTTPS certificates not available
            </p>
            <p class="text-xs text-gray-400 mt-1">
              Apps won't work over Tailscale until you enable MagicDNS and HTTPS in your Tailscale admin.
              Go to{" "}
              <a
                href="https://login.tailscale.com/admin/dns"
                target="_blank"
                rel="noopener noreferrer"
                class="text-red-400 hover:text-red-300 underline"
              >
                Tailscale Admin &gt; DNS
              </a>
              , make sure <span class="font-medium text-gray-300">MagicDNS</span> is enabled, then
              scroll down and enable{" "}
              <span class="font-medium text-gray-300">HTTPS Certificates</span>.
              Refresh this page after enabling.
            </p>
          </div>
        </section>
      )}

      {/* Exit node approval banner */}
      {status?.exit_node_running && status?.exit_node_approved === false && (
        <section class="bg-amber-900/20 border border-amber-500/30 rounded-lg p-4 flex gap-3">
          <span class="text-amber-400 shrink-0 text-lg">&#9888;</span>
          <div>
            <p class="text-sm font-medium text-amber-300">
              Exit node needs approval
            </p>
            <p class="text-xs text-gray-400 mt-1">
              {status.provider === "headscale"
                ? "Your exit node is connected but its advertised route still needs approval in Headscale. Run headscale nodes list-routes, then approve 0.0.0.0/0 for the MyGround node."
                : <>Your exit node is running but hasn't been approved yet. Go to{" "}
              <a
                href="https://login.tailscale.com/admin/machines"
                target="_blank"
                rel="noopener noreferrer"
                class="text-amber-400 hover:text-amber-300 underline"
              >
                Tailscale Admin &gt; Machines
              </a>
              , find <span class="font-mono text-gray-300">myground</span>,
              click the <span class="font-medium text-gray-300">...</span> menu,
              and select{" "}
              <span class="font-medium text-gray-300">
                Edit route settings &gt; Use as exit node
              </span>
              .</>}
            </p>
          </div>
        </section>
      )}

      {/* Configuration */}
      <section class="bg-gray-900 rounded-lg p-5 space-y-4">
        <h2 class="text-sm font-medium text-gray-400 uppercase tracking-wider">
          Configuration
        </h2>

        {!status?.enabled ? (
          <>
            <div class="grid grid-cols-2 gap-2">
              <button
                onClick={() => setProvider("tailscale")}
                class={`px-3 py-2 rounded text-sm ${provider === "tailscale" ? "bg-amber-600 text-white" : "bg-gray-800 text-gray-300"}`}
              >
                Tailscale
              </button>
              <button
                onClick={() => setProvider("headscale")}
                class={`px-3 py-2 rounded text-sm ${provider === "headscale" ? "bg-amber-600 text-white" : "bg-gray-800 text-gray-300"}`}
              >
                Headscale
              </button>
            </div>
            <TailscaleGuide provider={provider} />
            {provider === "headscale" && (
              <input
                type="url"
                value={loginServer}
                onInput={(e) => setLoginServer((e.target as HTMLInputElement).value)}
                placeholder="https://vpn.example.com"
                class="w-full px-3 py-2 bg-gray-800 border border-gray-700 rounded text-gray-100 font-mono text-sm focus:outline-none focus:border-gray-500"
              />
            )}
            <div class="flex gap-2 mt-1">
              <input
                type="text"
                value={authKey}
                onInput={(e) =>
                  setAuthKey((e.target as HTMLInputElement).value)
                }
                placeholder={provider === "headscale" ? "Headscale reusable pre-auth key" : "tskey-auth-..."}
                class="flex-1 px-3 py-2 bg-gray-800 border border-gray-700 rounded text-gray-100 font-mono text-sm focus:outline-none focus:border-gray-500"
              />
              <button
                onClick={handleSave}
                disabled={saving || !authKey.trim() || (provider === "headscale" && !loginServer.trim())}
                class="px-4 py-2 bg-amber-600 hover:bg-amber-500 text-white text-sm rounded disabled:opacity-50"
              >
                {saving ? "Enabling..." : "Enable"}
              </button>
            </div>
          </>
        ) : (
          <div class="space-y-3">
            <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2">
              <p class="text-sm text-gray-300">
                {status.provider === "headscale" ? "Headscale" : "Tailscale"} is enabled. Apps get individual sidecar containers for private access.
              </p>
              <button
                onClick={handleDisable}
                disabled={saving}
                class="px-4 py-2 bg-red-600/80 hover:bg-red-500 text-white text-sm rounded disabled:opacity-50 shrink-0 self-start sm:self-auto"
              >
                {saving ? "Disabling..." : "Disable"}
              </button>
            </div>
            <div class="py-2 px-3 bg-gray-800 rounded space-y-2">
              <div>
                <p class="text-sm text-gray-200">Auth key</p>
                <p class="text-xs text-gray-500">
                  New apps join the network with this key. Paste a new reusable key when the old one expires; apps already connected stay connected.
                </p>
              </div>
              <div class="flex gap-2">
                <input
                  type="text"
                  aria-label="New auth key"
                  value={newKey}
                  onInput={(e) => setNewKey((e.target as HTMLInputElement).value)}
                  placeholder={status.provider === "headscale" ? "Headscale reusable pre-auth key" : "tskey-auth-..."}
                  class="flex-1 min-w-0 px-3 py-2 bg-gray-900 border border-gray-700 rounded text-gray-100 font-mono text-sm focus:outline-none focus:border-gray-500"
                />
                <button
                  onClick={handleReplaceKey}
                  disabled={replacingKey || !newKey.trim()}
                  class="px-4 py-2 bg-amber-600 hover:bg-amber-500 text-white text-sm rounded disabled:opacity-50 shrink-0"
                >
                  {replacingKey ? "Replacing..." : "Replace"}
                </button>
              </div>
              {keyNotice && <p class="text-xs text-green-400">{keyNotice}</p>}
            </div>
            {status.exit_node_running && (
              <div class="space-y-2">
                <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 py-2 px-3 bg-gray-800 rounded">
                  <div>
                    <p class="text-sm text-gray-200">Route exit node DNS through Pi-hole</p>
                    <p class="text-xs text-gray-500">
                      {status.pihole_installed
                        ? "When enabled, all exit node traffic uses Pi-hole for ad blocking"
                        : "Install Pi-hole to enable network-wide ad blocking on your exit node"}
                    </p>
                  </div>
                  {status.pihole_installed ? (
                    <button
                      onClick={async () => {
                        const enabling = !status.pihole_dns;
                        setPiholeAction(enabling ? "enable" : "disable");
                        setSavingPihole(true);
                        setError("");
                        setPiholeLines([]);
                        const success = await api.togglePiholeDns(
                          enabling,
                          (line) => setPiholeLines((prev) => [...prev, line]),
                        );
                        if (!success) {
                          setPiholeLines((prev) =>
                            prev.some(l => l.startsWith("Error")) ? prev : [...prev, "Error: operation failed"],
                          );
                        }
                        setSavingPihole(false);
                        refetch();
                      }}
                      disabled={savingPihole || saving}
                      class={`px-3 py-1 text-xs rounded disabled:opacity-50 shrink-0 ${
                        savingPihole
                          ? "bg-amber-600 text-white"
                          : status.pihole_dns
                            ? "bg-red-600/80 hover:bg-red-500 text-white"
                            : "bg-green-600/80 hover:bg-green-500 text-white"
                      }`}
                    >
                      {savingPihole
                        ? piholeAction === "enable" ? "Enabling..." : "Disabling..."
                        : status.pihole_dns ? "Disable" : "Enable"}
                    </button>
                  ) : (
                    <a
                      href="/app/pihole"
                      class="px-3 py-1 text-xs rounded bg-amber-600 hover:bg-amber-500 text-white shrink-0"
                    >
                      Install Pi-hole
                    </a>
                  )}
                </div>
                {piholeLines.length > 0 && (
                  <div class="bg-gray-950 rounded border border-gray-800 overflow-hidden">
                    <div ref={piholeLogRef} class="max-h-40 overflow-y-auto p-3 font-mono text-xs leading-relaxed">
                      {piholeLines.map((line, i) => (
                        <div key={i} class={line.startsWith("Error") ? "text-red-400" : line.startsWith("Warning") ? "text-yellow-400" : "text-green-400"}>
                          {line}
                        </div>
                      ))}
                      {savingPihole && (
                        <div class="text-gray-500 animate-pulse mt-1">...</div>
                      )}
                      {!savingPihole && (
                        <button
                          onClick={() => setPiholeLines([])}
                          class="mt-2 text-gray-500 hover:text-gray-400 text-xs"
                        >
                          Clear
                        </button>
                      )}
                    </div>
                  </div>
                )}
                <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 py-2 px-3 bg-gray-800 rounded">
                  <div>
                    <p class="text-sm text-gray-200">SSH port forwarding</p>
                    <p class="text-xs text-gray-500">
                      Forward port 22 from the exit node to the host machine for SSH access over the private network
                    </p>
                  </div>
                  <button
                    onClick={async () => {
                      setSavingSsh(true);
                      setError("");
                      try {
                        await api.saveTailscaleConfig({
                          enabled: true,
                          ssh_forward: !status.ssh_forward,
                        });
                        refetch();
                      } catch (err: unknown) {
                        setError(err instanceof Error ? err.message : "Failed to toggle SSH forwarding");
                      } finally {
                        setSavingSsh(false);
                      }
                    }}
                    disabled={savingSsh || saving}
                    class={`px-3 py-1 text-xs rounded disabled:opacity-50 shrink-0 ${
                      savingSsh
                        ? "bg-amber-600 text-white"
                        : status.ssh_forward
                          ? "bg-red-600/80 hover:bg-red-500 text-white"
                          : "bg-green-600/80 hover:bg-green-500 text-white"
                    }`}
                  >
                    {savingSsh
                      ? status.ssh_forward ? "Disabling..." : "Enabling..."
                      : status.ssh_forward ? "Disable" : "Enable"}
                  </button>
                </div>
              </div>
            )}
          </div>
        )}

        {error && <p class="text-red-400 text-sm">{error}</p>}
      </section>

      {/* Per-app list */}
      {status?.enabled && status.apps.length > 0 && (
        <section class="bg-gray-900 rounded-lg p-5 space-y-4">
          <div class="flex items-center justify-between">
            <h2 class="text-sm font-medium text-gray-400 uppercase tracking-wider">
              Apps on Private Network
            </h2>
            <button
              onClick={handleRefresh}
              disabled={refreshing}
              class="px-3 py-1 bg-gray-700 hover:bg-gray-600 text-gray-300 text-xs rounded disabled:opacity-50"
            >
              {refreshing ? "Refreshing..." : "Refresh All"}
            </button>
          </div>
          <div class="space-y-2">
            {status.apps.map((svc) => (
              <div
                key={svc.app_id}
                class="py-2.5 px-3 bg-gray-800 rounded space-y-1.5"
              >
                <div class="flex items-center justify-between gap-2">
                  <div class="flex items-center gap-2">
                    <span class="text-gray-200 font-medium">
                      {svc.app_id}
                    </span>
                    {!svc.tailscale_disabled && svc.auth_key_rejected && (
                      <span class="text-xs px-1.5 py-0.5 rounded bg-red-900/50 text-red-400">
                        key rejected
                      </span>
                    )}
                    {!svc.tailscale_disabled && !svc.auth_key_rejected && (
                      <span
                        class={`text-xs px-1.5 py-0.5 rounded ${
                          svc.sidecar_running
                            ? "bg-green-900/50 text-green-400"
                            : "bg-yellow-900/50 text-yellow-400"
                        }`}
                      >
                        {svc.sidecar_running ? "running" : "stopped"}
                      </span>
                    )}
                    {svc.tailscale_disabled && (
                      <span class="text-xs text-gray-500">disabled</span>
                    )}
                  </div>
                  <button
                    onClick={() => handleToggle(svc.app_id, svc.tailscale_disabled)}
                    disabled={toggling === svc.app_id}
                    class={`px-3 py-1 text-xs rounded disabled:opacity-50 shrink-0 ${
                      svc.tailscale_disabled
                        ? "bg-green-600/80 hover:bg-green-500 text-white"
                        : "bg-gray-600 hover:bg-gray-500 text-gray-200"
                    }`}
                  >
                    {toggling === svc.app_id
                      ? "..."
                      : svc.tailscale_disabled
                        ? "Enable"
                        : "Disable"}
                  </button>
                </div>
                {svc.url && !svc.tailscale_disabled && (
                  <a
                    href={svc.url}
                    target="_blank"
                    rel="noopener noreferrer"
                    class="block text-amber-400 hover:text-amber-300 text-xs font-mono underline truncate"
                  >
                    {svc.url}
                  </a>
                )}
              </div>
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
