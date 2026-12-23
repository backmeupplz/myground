import { it, expect, afterEach, vi } from "vitest";
import { render, screen, cleanup, fireEvent, waitFor } from "@testing-library/preact";
import { JobDialog } from "./job-dialog";
import { api, type BackupJobWithApp } from "../api";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("verifies a job with the default destination's keys where it has none", async () => {
  const keys = { s3_access_key: "AK", s3_secret_key: "***" };
  const config = Promise.resolve({
    version: "0.1.0",
    default_remote_destination: { repository: "s3:https://h/default", ...keys },
  });
  vi.spyOn(api, "globalConfig").mockReturnValue(config);
  const verify = vi.spyOn(api, "verifyBackup").mockResolvedValue({ ok: true, message: "Bucket reached" });
  const editJob = {
    id: "j",
    app_id: "memos",
    destination_type: "remote",
    repository: "s3:https://h/own",
  } as BackupJobWithApp;

  render(<JobDialog apps={[]} editJob={editJob} onClose={() => {}} onSaved={() => {}} />);
  await waitFor(() => expect(api.globalConfig).toHaveBeenCalled());
  await config;
  await new Promise((r) => setTimeout(r)); // let the loaded config render
  fireEvent.click(screen.getByText("Verify"));

  expect(await screen.findByText("Bucket reached")).toBeTruthy();
  expect(verify).toHaveBeenCalledWith({ repository: "s3:https://h/own", password: undefined, ...keys });

  fireEvent.input(screen.getByDisplayValue("s3:https://h/own"), { target: { value: "s3:https://h/other" } });
  await waitFor(() => expect(screen.queryByText("Bucket reached")).toBeNull());
});
