import { describe, it, expect, afterEach, vi } from "vitest";
import { render, screen, waitFor, cleanup, fireEvent } from "@testing-library/preact";
import { Tailscale } from "./tailscale";
import { mockFetch, mockFetchPending } from "../test-utils";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Tailscale", () => {
  it("shows loading state initially", () => {
    mockFetchPending();
    render(<Tailscale />);
    expect(screen.getByText("Loading...")).toBeTruthy();
  });

  it("shows setup form when disabled", async () => {
    mockFetch({
      "/api/tailscale/status": {
        enabled: false,
        provider: "tailscale",
        login_server: null,
        exit_node_running: false,
        exit_node_approved: null,
        tailnet: null,
        apps: [],
      },
    });
    render(<Tailscale />);
    await waitFor(() => {
      expect(screen.getByText("Private Network")).toBeTruthy();
      expect(screen.getByText("Disabled")).toBeTruthy();
      expect(screen.getByText("Enable")).toBeTruthy();
    });
  });

  it("shows enabled status with exit node running", async () => {
    mockFetch({
      "/api/tailscale/status": {
        enabled: true,
        provider: "tailscale",
        login_server: null,
        exit_node_running: true,
        exit_node_approved: true,
        tailnet: "my-tailnet.ts.net",
        apps: [],
      },
    });
    render(<Tailscale />);
    await waitFor(() => {
      expect(screen.getByText("Tailscale")).toBeTruthy();
      expect(screen.getByText("Running")).toBeTruthy();
    });
  });

  it("flags apps whose auth key was refused and replaces the key", async () => {
    mockFetch({
      "/api/tailscale/status": {
        enabled: true,
        provider: "tailscale",
        login_server: null,
        exit_node_running: true,
        exit_node_approved: true,
        tailnet: "my-tailnet.ts.net",
        apps: [
          {
            app_id: "plaintext",
            hostname: "myground-plaintext",
            url: null,
            sidecar_running: true,
            tailscale_disabled: false,
            auth_key_rejected: true,
          },
        ],
      },
      "/api/tailscale/config": { ok: true, message: "Auth key replaced" },
    });
    render(<Tailscale />);
    await waitFor(() => {
      expect(screen.getByText("Tailscale refused the auth key")).toBeTruthy();
      expect(screen.getByText("key rejected")).toBeTruthy();
    });

    const input = screen.getByLabelText("New auth key");
    fireEvent.input(input, { target: { value: "tskey-client-abc" } });
    fireEvent.click(screen.getByText("Replace"));
    await waitFor(() => expect(screen.getByText(/should start with/)).toBeTruthy());

    fireEvent.input(input, { target: { value: " tskey-auth-new " } });
    fireEvent.click(screen.getByText("Replace"));
    await waitFor(() => {
      const put = vi
        .mocked(globalThis.fetch)
        .mock.calls.find(([url]) => String(url).includes("/api/tailscale/config"));
      expect(put).toBeTruthy();
      expect(JSON.parse(String(put![1]!.body))).toEqual({
        enabled: true,
        auth_key: "tskey-auth-new",
      });
      expect(screen.getByText(/Key replaced/)).toBeTruthy();
    });
  });

  it("shows the server's error when replacing the key fails", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation((url) => {
      if (String(url).includes("/api/tailscale/config")) {
        return Promise.resolve(
          new Response(JSON.stringify({ ok: false, message: "An auth key has only letters, digits, dashes and underscores" }), {
            status: 400,
          }),
        );
      }
      return Promise.resolve(
        new Response(
          JSON.stringify({
            enabled: true,
            provider: "headscale",
            login_server: "https://vpn.example.com",
            exit_node_running: true,
            exit_node_approved: true,
            tailnet: null,
            apps: [],
          }),
        ),
      );
    });
    render(<Tailscale />);
    const input = await screen.findByLabelText("New auth key");
    fireEvent.input(input, { target: { value: "hs-key" } });
    fireEvent.click(screen.getByText("Replace"));
    await waitFor(() =>
      expect(screen.getByText("An auth key has only letters, digits, dashes and underscores")).toBeTruthy(),
    );
    expect(screen.queryByText(/Key replaced/)).toBeNull();
  });

  it("offers Headscale without removing the Tailscale choice", async () => {
    mockFetch({
      "/api/tailscale/status": {
        enabled: false,
        provider: "tailscale",
        login_server: null,
        exit_node_running: false,
        exit_node_approved: null,
        tailnet: null,
        apps: [],
      },
    });
    render(<Tailscale />);
    await waitFor(() => expect(screen.getByText("Headscale")).toBeTruthy());
    expect(screen.getByText("Tailscale")).toBeTruthy();
  });
});
