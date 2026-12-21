import { describe, it, expect, afterEach, vi } from "vitest";
import { render, screen, waitFor, cleanup, fireEvent } from "@testing-library/preact";
import { route } from "preact-router";
import { Dashboard } from "./dashboard";
import type { AppInfo } from "../api";
import { mockFetchPending } from "../test-utils";

vi.mock("preact-router", async (orig) => ({
  ...(await orig<typeof import("preact-router")>()),
  route: vi.fn(),
}));

const mockApps: AppInfo[] = [
  {
    id: "whoami",
    name: "Whoami",
    description: "Simple HTTP app",
    icon: "globe",
    category: "utilities",
    installed: false,
    kept_backups: false,
    kept_data: false,
    kept_data_missing: false,
    has_storage: false,
    backup_supported: true,
    containers: [],
    storage: [],
    port: null,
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
    status: "not_installed",
    status_detail: "Not installed",
    ready: false,
    vpn_enabled: false,
    storage_volumes: [],
  },
  {
    id: "filebrowser",
    name: "File Browser",
    description: "Web-based file manager",
    icon: "folder",
    category: "files",
    installed: true,
    kept_backups: false,
    kept_data: false,
    kept_data_missing: false,
    has_storage: false,
    backup_supported: false,
    containers: [
      { name: "myground-filebrowser", state: "running", status: "Up 2h" },
    ],
    storage: [],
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
  },
];

/** `/api/apps` answers with `apps`; everything else (stats, health) fails. */
function mockApi(apps: AppInfo[], available: unknown[] = []) {
  vi.spyOn(globalThis, "fetch").mockImplementation((url) =>
    String(url).endsWith("/api/apps")
      ? Promise.resolve(new Response(JSON.stringify(apps)))
      : String(url).endsWith("/api/apps/available")
        ? Promise.resolve(new Response(JSON.stringify(available)))
        : Promise.reject(new Error("offline")),
  );
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Dashboard", () => {
  it("shows loading state initially", () => {
    mockFetchPending();
    render(<Dashboard />);
    expect(screen.getByText("Loading apps...")).toBeTruthy();
  });

  it("shows only installed apps and add button", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify(mockApps)),
    );

    render(<Dashboard />);

    await waitFor(() => {
      expect(screen.getByText("File Browser")).toBeTruthy();
      expect(screen.getByText("Add App")).toBeTruthy();
      // Not-installed apps should NOT appear
      expect(screen.queryByText("Whoami")).toBeNull();
    });
  });

  it("shows correct status badges for installed apps", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify(mockApps)),
    );

    render(<Dashboard />);

    await waitFor(() => {
      expect(screen.getByText("Running")).toBeTruthy();
      // Not Installed badge should not appear
      expect(screen.queryByText("Not Installed")).toBeNull();
    });
  });

  it("lists removed apps whose data is kept", async () => {
    const apps = [{ ...mockApps[0], kept_data: true }, mockApps[1]];
    mockApi(apps);
    render(<Dashboard />);
    expect(await screen.findByText("Removed apps")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Whoami" })).toBeTruthy();
  });

  it("shows no removed apps section when nothing is kept", async () => {
    mockApi(mockApps);
    render(<Dashboard />);
    await screen.findByText("File Browser");
    expect(screen.queryByText("Removed apps")).toBeNull();
  });

  it("sends the install banner to the removed instance the install picks up", async () => {
    // File Browser is installed and a second one was removed with its data kept.
    const kept = { ...mockApps[1], id: "filebrowser-2", installed: false, kept_data: true };
    const available = [{
      id: "filebrowser", name: "File Browser", description: "Files", icon: "", category: "files",
      backup_supported: false, has_health_check: false, website: "", install_variables: [],
      storage_volumes: [], has_storage: false,
    }];
    mockApi([mockApps[1], kept], available);
    render(<Dashboard />);
    fireEvent.click(await screen.findByText("Add App"));
    fireEvent.click(await screen.findByText("Files"));
    fireEvent.click(await screen.findByRole("button", { name: "Forget its data first" }));
    expect(route).toHaveBeenCalledWith("/app/filebrowser-2");
  });
  it("says the kept data is gone when its folders were deleted", async () => {
    const kept = { ...mockApps[1], id: "filebrowser-2", installed: false, kept_data: true, kept_data_missing: true };
    const available = [{
      id: "filebrowser", name: "File Browser", description: "Files", icon: "", category: "files",
      backup_supported: false, has_health_check: false, website: "", install_variables: [],
      storage_volumes: [], has_storage: false,
    }];
    mockApi([mockApps[1], kept], available);
    render(<Dashboard />);
    fireEvent.click(await screen.findByText("Add App"));
    fireEvent.click(await screen.findByText("Files"));
    expect(await screen.findByText(/some of its data folders are missing now/)).toBeTruthy();
    expect(screen.queryByText(/kept File Browser's data/)).toBeNull();
  });
});
