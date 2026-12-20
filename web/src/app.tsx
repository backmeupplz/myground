import { useState, useEffect } from "preact/hooks";
import Router from "preact-router";
import { api, setOnUnauthorized, type HealthResponse, type UpdateStatus } from "./api";
import { Dashboard } from "./pages/dashboard";
import { AppDetail } from "./pages/app-detail";
import { Settings } from "./pages/settings";
import { Backups } from "./pages/backups";
import { SnapshotDetail } from "./pages/snapshot-detail";
import { Tailscale } from "./pages/tailscale";
import { Cloudflare } from "./pages/cloudflare";
import { Updates } from "./pages/updates";
import { Setup } from "./pages/setup";
import { Login } from "./pages/login";
import { Sidebar } from "./components/sidebar";
import { FeedbackLink } from "./components/feedback-link";

type AuthState = "loading" | "setup" | "login" | "authenticated";

export function App() {
  const [authState, setAuthState] = useState<AuthState>("loading");
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [currentPath, setCurrentPath] = useState(window.location.pathname);
  const [ipCopied, setIpCopied] = useState(false);
  const [tailnetCopied, setTailnetCopied] = useState(false);
  const [updateStatus, setUpdateStatus] = useState<UpdateStatus | null>(null);

  const checkAuth = () => {
    api
      .authStatus()
      .then((status) => {
        if (status.setup_required) {
          setAuthState("setup");
        } else if (status.authenticated) {
          setAuthState("authenticated");
        } else {
          setAuthState("login");
        }
      })
      .catch(() => setAuthState("login"));
  };

  useEffect(() => {
    // Set up 401 handler
    setOnUnauthorized(() => setAuthState("login"));
    checkAuth();
  }, []);

  useEffect(() => {
    if (authState === "authenticated") {
      api.health().then(setHealth).catch(() => setHealth(null));
      api.updateStatus().then(setUpdateStatus).catch((e) => console.warn("Failed to load update status:", e));
    }
  }, [authState]);

  if (authState === "loading") {
    return (
      <div class="min-h-screen bg-gray-950 flex flex-col items-center justify-center">
        <p class="text-gray-500">Connecting...</p>
        <FeedbackLink />
      </div>
    );
  }

  if (authState === "setup") {
    return <Setup onComplete={checkAuth} />;
  }

  if (authState === "login") {
    return <Login onLogin={checkAuth} />;
  }

  const handleLogout = async () => {
    await api.logout().catch((e) => console.warn("Logout error:", e));
    setAuthState("login");
    setHealth(null);
  };

  return (
    <div class="h-screen bg-gray-950 text-gray-100 flex overflow-hidden">
      {health && (
        <Sidebar
          currentPath={currentPath}
          updateAvailable={
            !!updateStatus &&
            (updateStatus.myground_update_available ||
              updateStatus.apps.some((s) => s.update_available))
          }
        />
      )}

      <div class="flex-1 flex flex-col min-w-0 overflow-y-auto">
        <header class="px-6 py-4 flex items-center gap-3 border-b border-gray-800">
          <a href="/" class="text-xl font-bold hover:text-gray-300">
            MyGround
          </a>
          {health && (
            <span class="text-xs text-gray-500">v{health.version}</span>
          )}
          {updateStatus && (updateStatus.myground_update_available || updateStatus.apps.some(s => s.update_available)) && (
            <a
              href="/updates"
              class="px-2 py-0.5 bg-blue-600/20 text-blue-400 text-xs rounded-full hover:bg-blue-600/30"
            >
              Update available
            </a>
          )}
          <div class="flex-1" />
          {(health?.server_ip || health?.tailnet_name) && (
            <div class="flex flex-col items-end gap-0.5">
              {health?.tailnet_name && (
                <button
                  class="text-xs text-gray-500 hover:text-gray-300 font-mono cursor-pointer"
                  title="Click to copy tailnet domain"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(health.tailnet_name!);
                      setTailnetCopied(true);
                      setTimeout(() => setTailnetCopied(false), 2000);
                    } catch {}
                  }}
                >
                  {tailnetCopied ? "Copied!" : health.tailnet_name}
                </button>
              )}
              {health?.server_ip && (
                <button
                  class="text-xs text-gray-500 hover:text-gray-300 font-mono cursor-pointer"
                  title="Click to copy IP"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(health.server_ip!);
                      setIpCopied(true);
                      setTimeout(() => setIpCopied(false), 2000);
                    } catch {}
                  }}
                >
                  {ipCopied ? "Copied!" : health.server_ip}
                </button>
              )}
            </div>
          )}
        </header>

        {health ? (
          <Router onChange={(e) => setCurrentPath(e.url)}>
            <Dashboard path="/" />
            <AppDetail path="/app/:id" />
            <Backups path="/backups" />
            <SnapshotDetail path="/backups/snapshot/:id" />
            <Tailscale path="/tailscale" />
            <Cloudflare path="/cloudflare" />
            <Updates path="/updates" />
            <Settings path="/settings" onLogout={handleLogout} />
          </Router>
        ) : (
          <div class="flex-1 flex flex-col items-center justify-center">
            <p class="text-gray-500">Connecting...</p>
            <FeedbackLink />
          </div>
        )}
      </div>
    </div>
  );
}
