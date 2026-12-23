import { describe, it, expect, afterEach, vi } from "vitest";
import { render, screen, cleanup, fireEvent } from "@testing-library/preact";
import { Setup } from "./setup";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Setup", () => {
  it("renders welcome step initially", () => {
    render(<Setup onComplete={() => {}} />);
    expect(screen.getByText("Welcome to MyGround")).toBeTruthy();
    expect(screen.getByText("Get Started")).toBeTruthy();
  });

  it("shows step indicators", () => {
    render(<Setup onComplete={() => {}} />);
    expect(screen.getByText("Welcome")).toBeTruthy();
    expect(screen.getByText("Account")).toBeTruthy();
    expect(screen.getByText("Storage")).toBeTruthy();
    expect(screen.getByText("Apps")).toBeTruthy();
    expect(screen.getByText("Done")).toBeTruthy();
  });

  it("describes the setup steps", () => {
    render(<Setup onComplete={() => {}} />);
    expect(screen.getByText("Create your admin account")).toBeTruthy();
    expect(
      screen.getByText("Choose where to store app data"),
    ).toBeTruthy();
  });
});

const available = (id: string, name: string, backup_supported = true) => ({
  id,
  name,
  description: name,
  icon: "",
  category: "",
  backup_supported,
  has_health_check: false,
  website: "",
  install_variables: [],
  storage_volumes: [],
});

/** Serve the API for the wizard and record every PUT. */
function mockServer({ keptBackups = [] as string[], refuseBackup = "" } = {}) {
  const puts: { path: string; body: unknown }[] = [];
  const installed: string[] = [];
  const installs: unknown[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation((url, init) => {
    const path = String(url);
    const json = (body: unknown, status = 200) =>
      Promise.resolve(new Response(JSON.stringify(body), { status }));
    if (init?.method === "PUT") {
      puts.push({ path, body: JSON.parse(String(init.body)) });
      if (refuseBackup && path === `/api/apps/${refuseBackup}/backup`) {
        return json({ ok: false, message: "disk full" }, 400);
      }
      return json({ ok: true, message: "" });
    }
    const install = path.match(/^\/api\/apps\/([^/]+)\/install$/);
    if (install) {
      installed.push(install[1]);
      installs.push(JSON.parse(String(init?.body)));
      return json({ ok: true, message: `App ${install[1]} installed` });
    }
    if (path === "/api/apps/available") {
      return json([
        available("memos", "Memos"),
        available("mealie", "Mealie"),
        available("whoami", "Whoami", false),
      ]);
    }
    if (path === "/api/apps") {
      return json([
        ...keptBackups.filter((id) => !installed.includes(id)).map((id) => ({ id, kept_backups: true })),
        ...installed.map((id) => ({ id, kept_backups: false, deploying: false })),
      ]);
    }
    if (path === "/api/config") return json({ version: "1", default_storage_path: "/data" });
    if (path === "/api/backup/aws-setup") {
      return json({ repository: "s3:https://s3.us-east-1.amazonaws.com/b", s3_access_key: "AK", s3_secret_key: "SK" });
    }
    if (path.startsWith("/api/browse")) return json({ path: "/mnt/usb", entries: [] });
    return json({ ok: true, message: "" });
  });
  return { puts, installs, backups: () => puts.filter((p) => p.path.endsWith("/backup")) };
}

const click = async (name: string | RegExp) => fireEvent.click(await screen.findByRole("button", { name }));

async function pickApps(apps: string[]) {
  await screen.findByText("Pick apps to install");
  for (const app of apps) await click(new RegExp(app));
  await click(`Next (${apps.length})`);
  await screen.findByText("You're all set!");
}

/** Click through to the backups page. */
async function walkToBackups(pickStorage = false) {
  const { container } = render(<Setup onComplete={() => {}} />);
  await click("Get Started");
  const fields = container.querySelectorAll("input");
  ["admin", "password1", "password1"].forEach((v, i) => fireEvent.input(fields[i], { target: { value: v } }));
  await click("Create Account");
  if (pickStorage) {
    await click("Choose a different path...");
    await screen.findByText("No subdirectories");
    await click("Select this folder");
  } else {
    await click("Use Default");
  }
  for (const heading of ["Access your apps from anywhere", "Protect your traffic with a VPN", "Put apps on your own domain"]) {
    await screen.findByText(heading);
    await click("Skip");
  }
  await screen.findByText("Set up automatic backups");
  return container;
}

/** Click through to the apps page; `backup` sets a local destination on the way. */
async function walkToApps(backup: boolean, pickStorage = false) {
  await walkToBackups(pickStorage);
  if (backup) {
    fireEvent.click(screen.getByLabelText("Back up to a local drive"));
    // Nothing would be saved without a folder
    expect((screen.getByRole("button", { name: "Save" }) as HTMLButtonElement).disabled).toBe(true);
    await click("Browse");
    await screen.findByText("No subdirectories");
    await click("Select this folder");
    await click("Save");
  } else {
    await click("Skip");
  }
}

/** Click through to the last page, picking `apps`. */
async function walkToLastPage(apps: string[], backup: boolean) {
  await walkToApps(backup);
  await pickApps(apps);
}

async function finish() {
  await click("Finish Setup");
  await screen.findByRole("button", { name: "Go to Dashboard" }, { timeout: 10_000 });
}

const daily = { enabled: true, local: [{}], remote: [], schedule: "daily" };

// Finishing waits for the wizard's 3 s deploy poll
describe("Setup backups", { timeout: 15_000 }, () => {
  it("gives each installed app one daily job for the picked destination", async () => {
    const server = mockServer();
    await walkToLastPage(["Memos", "Mealie", "Whoami"], true);
    expect(screen.getByText("Backups: Local (/mnt/usb)")).toBeTruthy();
    expect(screen.getByText("Daily (2 AM UTC): Memos, Mealie")).toBeTruthy();
    expect(screen.getByText(/^Not backed up.*: Whoami$/)).toBeTruthy();
    await finish();
    expect(server.puts[0]).toMatchObject({
      path: "/api/config",
      body: { default_local_destination: { repository: "/mnt/usb" } },
    });
    expect(server.backups()).toEqual([
      { path: "/api/apps/memos/backup", body: daily },
      { path: "/api/apps/mealie/backup", body: daily },
    ]);
  });

  it("creates no jobs without a destination", async () => {
    const server = mockServer();
    await walkToLastPage(["Memos", "Mealie"], false);
    expect(screen.getByText("Backups not configured (you can enable it later)")).toBeTruthy();
    await finish();
    expect(server.backups()).toEqual([]);
  });

  it("leaves the jobs a reinstalled app kept", async () => {
    const server = mockServer({ keptBackups: ["memos"] });
    await walkToLastPage(["Memos", "Mealie"], true);
    expect(screen.getByText("Daily (2 AM UTC): Mealie")).toBeTruthy();
    expect(screen.getByText("Backup jobs kept from before: Memos")).toBeTruthy();
    await finish();
    expect(server.backups()).toEqual([{ path: "/api/apps/mealie/backup", body: daily }]);
  });

  it("names kept jobs without a destination too", async () => {
    mockServer({ keptBackups: ["memos"] });
    await walkToLastPage(["Memos", "Mealie"], false);
    expect(screen.getByText("Backup jobs kept from before: Memos")).toBeTruthy();
  });

  it("forgets a destination that was unticked and skipped", async () => {
    mockServer();
    await walkToApps(true);
    await screen.findByText("Pick apps to install");
    await click("Back");
    fireEvent.click(await screen.findByLabelText("Back up to a local drive"));
    // Ticked, but without a bucket: nothing is saved for it
    fireEvent.click(screen.getByLabelText(/^Back up to the cloud/));
    await click("Skip");
    await pickApps(["Memos"]);
    expect(screen.getByText("Backups not configured (you can enable it later)")).toBeTruthy();
  });

  it("uses the bucket AWS setup created, also after Skip", async () => {
    const server = mockServer();
    const container = await walkToBackups();
    fireEvent.click(screen.getByLabelText(/^Back up to the cloud/));
    for (const field of [screen.getByPlaceholderText("AKIA..."), container.querySelector('input[type="password"]')!]) {
      fireEvent.input(field, { target: { value: "key" } });
    }
    await click("Quick Setup with AWS");
    await screen.findByText("S3 cloud backups configured.");
    await click("Skip");
    await pickApps(["Memos"]);
    expect(screen.getByText("Backups: S3")).toBeTruthy();
    await finish();
    expect(server.backups()).toEqual([
      { path: "/api/apps/memos/backup", body: { ...daily, local: [], remote: [{}] } },
    ]);
  });

  it("says which app's backups could not be set up", async () => {
    mockServer({ refuseBackup: "memos" });
    await walkToLastPage(["Memos", "Mealie"], true);
    await finish();
    expect(screen.getByText(/Couldn't set up backups for Memos/)).toBeTruthy();
    expect(screen.getByText("Daily (2 AM UTC): Mealie")).toBeTruthy();
  });

  it("installs apps in the storage folder picked in the wizard", async () => {
    const server = mockServer();
    await walkToApps(false, true);
    await pickApps(["Memos"]);
    await finish();
    expect(server.installs).toEqual([{ variables: {}, storage_path: "/mnt/usb/memos" }]);
  });
});
