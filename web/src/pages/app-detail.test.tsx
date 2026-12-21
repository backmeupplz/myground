import { describe, it, expect, afterEach, vi } from "vitest";
import { render, screen, waitFor, cleanup, fireEvent } from "@testing-library/preact";
import { AppDetail } from "./app-detail";
import type { AppInfo } from "../api";

const mockApp: AppInfo = {
  id: "filebrowser",
  name: "File Browser",
  description: "Web-based file manager",
  icon: "folder",
  category: "files",
  installed: true,
  kept_backups: false,
  kept_data: false,
  kept_data_missing: false,
  has_storage: true,
  backup_supported: true,
  containers: [
    { name: "myground-filebrowser", state: "running", status: "Up 2h" },
  ],
  storage: [
    {
      name: "data",
      description: "Application data",
      container_path: "/srv",
      host_path: "/mnt/data/fb",
      disk_available_bytes: 50000000000,
      is_db_dump: false,
    },
  ],
  port: 9001,
  install_variables: [],
  env_overrides: {},
  has_backup_password: false,
  tailscale_disabled: false,
  lan_accessible: false,
  uses_host_network: false,
  supports_tailscale: false,
  update_available: false,
  supports_gpu: false,
  gpu_mode: null,
  has_health_check: false,
  deploying: false,
  status: "running",
  status_detail: "All containers running",
  ready: true,
  vpn_enabled: false,
  storage_volumes: [],
};

function mockFetch(apps: AppInfo[], afterDelete?: AppInfo[] | "refuse") {
  vi.spyOn(globalThis, "fetch").mockImplementation((url, init) => {
    const path = typeof url === "string" ? url : (url as Request).url;
    if (path.includes("/api/health")) {
      return Promise.resolve(new Response(JSON.stringify({ status: "ok", version: "0.1.0", server_ip: "192.168.1.10" })));
    }
    if (path.includes("/api/cloudflare/status")) {
      return Promise.resolve(new Response(JSON.stringify({ enabled: false, tunnel_running: false, tunnel_id: null, bindings: [] })));
    }
    if (path.includes("/api/vpn/config")) {
      return Promise.resolve(new Response(JSON.stringify({ enabled: false })));
    }
    if (init?.method === "DELETE") {
      if (afterDelete === "refuse") {
        return Promise.resolve(
          new Response(JSON.stringify({ ok: false, message: "photoprism uses its folder" }), { status: 400 }),
        );
      }
      if (afterDelete) apps = afterDelete;
      return Promise.resolve(new Response(JSON.stringify({ ok: true, message: "App deleted" })));
    }
    // Default: /api/apps
    return Promise.resolve(new Response(JSON.stringify(apps)));
  });
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("AppDetail", () => {
  it("renders app name and status", async () => {
    mockFetch([mockApp]);

    render(<AppDetail id="filebrowser" />);

    await waitFor(() => {
      expect(screen.getByText("File Browser")).toBeTruthy();
      expect(screen.getByText("Running")).toBeTruthy();
    });
  });

  it("renders Stop button for running app", async () => {
    mockFetch([mockApp]);

    render(<AppDetail id="filebrowser" />);

    await waitFor(() => {
      expect(screen.getByText("Stop")).toBeTruthy();
    });
  });

  it("renders Open button when app is ready with domain_url", async () => {
    const appWithDomain = { ...mockApp, domain_url: "https://fb.example.com" };
    mockFetch([appWithDomain]);

    render(<AppDetail id="filebrowser" />);

    await waitFor(() => {
      expect(screen.getByText("Open")).toBeTruthy();
    });
  });

  it("renders Open via LAN when app is ready with lan_accessible", async () => {
    const appWithLan = { ...mockApp, lan_accessible: true };
    mockFetch([appWithLan]);

    render(<AppDetail id="filebrowser" />);

    await waitFor(() => {
      expect(screen.getByText("Open via LAN")).toBeTruthy();
    });
  });

  it("does not render Open button when app is not ready", async () => {
    const notReady = { ...mockApp, ready: false };
    mockFetch([notReady]);

    render(<AppDetail id="filebrowser" />);

    await waitFor(() => {
      expect(screen.getByText("Stop")).toBeTruthy();
    });
    expect(screen.queryByText("Open")).toBeNull();
    expect(screen.queryByText("Open via Tailnet")).toBeNull();
    expect(screen.queryByText("Open via LAN")).toBeNull();
  });

  it("renders storage info", async () => {
    mockFetch([mockApp]);

    render(<AppDetail id="filebrowser" />);

    await waitFor(() => {
      expect(screen.getByText("Application data")).toBeTruthy();
      expect(screen.getByText(/free/)).toBeTruthy();
    });
  });

  it("shows not found for unknown app", async () => {
    mockFetch([]);

    render(<AppDetail id="nonexistent" />);

    await waitFor(() => {
      expect(screen.getByText("App not found.")).toBeTruthy();
    });
  });

  it("shows backup config section", async () => {
    mockFetch([mockApp]);

    render(<AppDetail id="filebrowser" />);

    await waitFor(() => {
      expect(screen.getByText("Backup")).toBeTruthy();
    });
  });

  describe("deleting what Remove keeps", () => {
    const deletes = () =>
      vi.mocked(fetch).mock.calls
        .filter(([, init]) => (init as RequestInit | undefined)?.method === "DELETE")
        .map(([url]) => String(url));

    it("Remove keeps the data unless the box is ticked", async () => {
      mockFetch([mockApp]);
      render(<AppDetail id="filebrowser" />);
      fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
      expect(screen.queryByText(/can't be undone/)).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Confirm" }));
      await waitFor(() => expect(deletes()).toEqual(["/api/apps/filebrowser"]));
    });

    it("Remove with the box ticked deletes the data too", async () => {
      mockFetch([{ ...mockApp, has_backup_password: true }]);
      render(<AppDetail id="filebrowser" />);
      fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
      fireEvent.click(screen.getByLabelText("Delete its data and backup settings too"));
      expect(screen.getByText(/can't be undone/)).toBeTruthy();
      expect(screen.getByText(/can't\s+be read without its backup password/)).toBeTruthy();
      expect(screen.getByRole("button", { name: "Copy" })).toBeTruthy();
      fireEvent.click(screen.getByRole("button", { name: "Confirm" }));
      await waitFor(() => expect(deletes()).toEqual(["/api/apps/filebrowser?purge=true"]));
      // The purge stops the app itself, once nothing stands in its way.
      const stops = vi.mocked(fetch).mock.calls.filter(([url]) => String(url).endsWith("/stop"));
      expect(stops).toEqual([]);
    });

    it("a refused purge keeps the app running and says why", async () => {
      mockFetch([mockApp], "refuse");
      render(<AppDetail id="filebrowser" />);
      fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
      fireEvent.click(screen.getByLabelText("Delete its data and backup settings too"));
      fireEvent.click(screen.getByRole("button", { name: "Confirm" }));
      expect((await screen.findByRole("alert")).textContent).toBe("photoprism uses its folder");
      const stops = vi.mocked(fetch).mock.calls.filter(([url]) => String(url).endsWith("/stop"));
      expect(stops).toEqual([]);
      fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
      expect(screen.queryByRole("alert")).toBeNull();
    });

    it("a removed app with kept data can be forgotten", async () => {
      const removed = { ...mockApp, installed: false, kept_data: true, status: "not_installed", containers: [] };
      mockFetch([removed], [{ ...removed, kept_data: false }]);
      render(<AppDetail id="filebrowser" />);
      expect(await screen.findByText("Forget This App")).toBeTruthy();
      fireEvent.click(screen.getByRole("button", { name: "Forget" }));
      expect(screen.getByText(/can't be undone/)).toBeTruthy();
      expect(screen.queryByLabelText("Delete its data and backup settings too")).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Confirm" }));
      await waitFor(() => expect(deletes()).toEqual(["/api/apps/filebrowser?purge=true"]));
      // The section goes once nothing is kept; the result stays on screen.
      await waitFor(() => expect(screen.queryByText("Forget This App")).toBeNull());
      expect(screen.getByRole("status").textContent).toBe("App deleted");
    });

    it("a forgotten instance that is gone still shows the result", async () => {
      const removed = { ...mockApp, installed: false, kept_data: true, status: "not_installed", containers: [] };
      mockFetch([removed], []);
      render(<AppDetail id="filebrowser" />);
      fireEvent.click(await screen.findByRole("button", { name: "Forget" }));
      fireEvent.click(screen.getByRole("button", { name: "Confirm" }));
      await waitFor(() => expect(screen.getByRole("status").textContent).toBe("App deleted"));
    });

    it("the install dialog says kept data comes back", async () => {
      const removed = { ...mockApp, installed: false, kept_data: true, has_storage: false, backup_supported: false, status: "not_installed", containers: [] };
      mockFetch([removed]);
      render(<AppDetail id="filebrowser" />);
      fireEvent.click(await screen.findByRole("button", { name: "Install" }));
      expect(await screen.findByText(/MyGround kept File Browser's data/)).toBeTruthy();
      expect(screen.getByRole("button", { name: "Forget its data first" })).toBeTruthy();
    });

    it("an app with nothing kept offers no Forget", async () => {
      mockFetch([{ ...mockApp, installed: false, status: "not_installed", containers: [] }]);
      render(<AppDetail id="filebrowser" />);
      await screen.findByRole("button", { name: "Install" });
      expect(screen.queryByText("Forget This App")).toBeNull();
    });
  });
});
