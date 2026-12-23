import { describe, it, expect, afterEach, vi } from "vitest";
import { render, screen, cleanup, fireEvent, waitFor } from "@testing-library/preact";
import { Settings } from "./settings";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Settings", () => {
  it("shows loading state initially", () => {
    vi.spyOn(globalThis, "fetch").mockReturnValue(new Promise(() => {}));
    render(<Settings />);
    expect(screen.getByText("Loading settings...")).toBeTruthy();
  });

  it("renders settings form after loading", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(
        JSON.stringify({
          version: "0.1.0",
          default_storage_path: null,
          backup: null,
        }),
      ),
    );

    render(<Settings />);

    await waitFor(() => {
      expect(screen.getByText("Settings")).toBeTruthy();
      expect(screen.getByText("Default Storage Path")).toBeTruthy();
      expect(screen.getByText("Default Local Backup Destination")).toBeTruthy();
    });
  });

  it("shows save button", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(
        JSON.stringify({ version: "0.1.0" }),
      ),
    );

    render(<Settings />);

    await waitFor(() => {
      expect(screen.getByText("Save")).toBeTruthy();
    });
  });

  it("displays current storage path", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(
        JSON.stringify({
          version: "0.1.0",
          default_storage_path: "/mnt/data",
        }),
      ),
    );

    render(<Settings />);

    await waitFor(() => {
      expect(screen.getByText("/mnt/data")).toBeTruthy();
    });
  });

  it("shows default placeholder when no storage path set", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(
        JSON.stringify({ version: "0.1.0" }),
      ),
    );

    render(<Settings />);

    await waitFor(() => {
      expect(
        screen.getByText("~/.myground/apps/ (default)"),
      ).toBeTruthy();
    });
  });

  it("says what Test Connection checked for a destination without a password", async () => {
    const message = "Bucket reached with these keys.";
    const answers: Record<string, unknown> = {
      "/api/config": {
        version: "0.1.0",
        default_remote_destination: { repository: "s3:https://h/b", s3_secret_key: "***" },
      },
      "/api/backup/verify": { ok: true, message },
      "/api/auth/api-keys": [],
    };
    vi.spyOn(globalThis, "fetch").mockImplementation(
      async (input) => new Response(JSON.stringify(answers[String(input)] ?? {})),
    );

    render(<Settings />);
    fireEvent.click((await screen.findAllByText("Test Connection"))[0]); // the second one tests the VPN

    expect(await screen.findByText(message)).toBeTruthy();
    expect(screen.queryByText(/snapshots\)/)).toBeNull();

    fireEvent.input(screen.getByDisplayValue("s3:https://h/b"), { target: { value: "s3:https://h/c" } });
    await waitFor(() => expect(screen.queryByText(message)).toBeNull());
  });

  it("drops the test result of a local folder when another one is picked", async () => {
    const message = "Folder found and writable.";
    const answers: Record<string, unknown> = {
      "/api/config": { version: "0.1.0", default_local_destination: { repository: "/mnt/a" } },
      "/api/backup/verify": { ok: true, message },
      "/api/auth/api-keys": [],
    };
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = String(input);
      return new Response(JSON.stringify(url.includes("browse") ? { path: "/mnt/b", entries: [] } : answers[url] ?? {}));
    });

    render(<Settings />);
    fireEvent.click((await screen.findAllByText("Test Connection"))[0]);
    expect(await screen.findByText(message)).toBeTruthy();

    fireEvent.click(screen.getAllByText("Browse").slice(-1)[0]); // the first one picks the storage path
    await screen.findByDisplayValue("/mnt/b");
    fireEvent.click(screen.getByText("Select this folder"));
    await waitFor(() => expect(screen.queryByText(message)).toBeNull());
    expect(screen.getByText("/mnt/b")).toBeTruthy();
  });
});
