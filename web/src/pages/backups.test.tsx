import { describe, it, expect, afterEach, vi } from "vitest";
import { render, screen, waitFor, cleanup, fireEvent } from "@testing-library/preact";
import { Backups } from "./backups";
import { mockFetch, mockFetchPending } from "../test-utils";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Backups", () => {
  it("shows loading state initially", () => {
    mockFetchPending();
    render(<Backups />);
    expect(screen.getByText("Loading...")).toBeTruthy();
  });

  it("shows no jobs message when none are configured", async () => {
    mockFetch({
      "/api/backup/jobs": [],
      "/api/apps": [],
    });
    render(<Backups />);
    await waitFor(() => {
      expect(screen.getByText("No backup jobs configured yet.")).toBeTruthy();
    });
  });

  it("renders heading after load", async () => {
    mockFetch({
      "/api/backup/jobs": [],
      "/api/apps": [],
    });
    render(<Backups />);
    await waitFor(() => {
      expect(screen.getByText("Backups")).toBeTruthy();
    });
  });

  it("lists snapshots of a removed app that kept its backups", async () => {
    mockFetch({
      "/api/apps/immich/backup/snapshots": [
        { id: "abcdef1234567890", time: "2026-12-19T03:00:00Z", paths: ["/data"], tags: ["immich/library"], hostname: "myground" },
      ],
      "/api/backup/jobs": [],
      "/api/apps": [
        { id: "immich", name: "Immich", installed: false, kept_backups: true, backup_supported: true, storage: [] },
        { id: "jellyfin", name: "Jellyfin", installed: false, kept_backups: false, backup_supported: true, storage: [] },
      ],
    });
    render(<Backups />);
    await waitFor(() => {
      expect(screen.getByText("abcdef12")).toBeTruthy();
    });
  });

  it("shows why a removed app's database restore was refused", async () => {
    const refusal = "immich is not installed. Install it again (it reuses its passwords, storage folders and backup jobs), then restore its database.";
    vi.spyOn(globalThis, "fetch").mockImplementation((url) => {
      const path = typeof url === "string" ? url : (url as Request).url;
      const json = (body: unknown, status = 200) => Promise.resolve(new Response(JSON.stringify(body), { status }));
      if (path.includes("/api/backup/restore/")) return json({ ok: false, message: refusal }, 400);
      if (path.includes("/api/apps/immich/backup/snapshots"))
        return json([{ id: "abcdef1234567890", time: "2026-12-19T03:00:00Z", paths: ["/data"], tags: ["immich/postgres"], hostname: "myground" }]);
      if (path.includes("/api/apps"))
        return json([{ id: "immich", name: "Immich", installed: false, kept_backups: true, backup_supported: true,
          storage: [{ name: "postgres", host_path: "/mnt/data/immich/postgres/", is_db_dump: true }] }]);
      return json([]);
    });
    render(<Backups />);
    fireEvent.click(await screen.findByText("Restore to DB"));
    fireEvent.input(screen.getByPlaceholderText("restore"), { target: { value: "restore" } });
    fireEvent.click(screen.getByText("Restore to Database"));
    await waitFor(() => {
      expect(screen.getByText(`Restore failed: ${refusal}`)).toBeTruthy();
    });
  });
  it("lets go of Restoring... once the restore finishes", async () => {
    const done = { restore_id: "r1", snapshot_id: "abcdef1234567890", app_id: "immich", status: "succeeded",
      phase: "done", started_at: "2026-12-21T12:00:00Z", log_lines: [] };
    vi.spyOn(globalThis, "fetch").mockImplementation((url) => {
      const path = typeof url === "string" ? url : (url as Request).url;
      const json = (body: unknown) => Promise.resolve(new Response(JSON.stringify(body)));
      if (path.includes("/progress")) return json(done);
      if (path.includes("/api/backup/restore/")) return json({ restore_id: "r1" });
      if (path.includes("/api/apps/immich/backup/snapshots"))
        return json([{ id: "abcdef1234567890", time: "2026-12-19T03:00:00Z", paths: ["/data"], tags: ["immich/postgres"], hostname: "myground" }]);
      if (path.includes("/api/apps"))
        return json([{ id: "immich", name: "Immich", installed: true, kept_backups: false, backup_supported: true,
          storage: [{ name: "postgres", host_path: "/mnt/data/immich/postgres/", is_db_dump: true }] }]);
      return json([]);
    });
    render(<Backups />);
    fireEvent.click(await screen.findByText("Restore to DB"));
    fireEvent.input(screen.getByPlaceholderText("restore"), { target: { value: "restore" } });
    fireEvent.click(screen.getByText("Restore to Database"));
    expect(await screen.findByText("Restoring...")).toBeTruthy();
    await screen.findByText("Restore completed successfully", {}, { timeout: 4000 });
    expect(screen.queryByText("Restoring...")).toBeNull();
    expect(screen.getByText("Restore to DB")).toBeTruthy();
  });
});
