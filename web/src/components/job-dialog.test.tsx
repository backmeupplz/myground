import { it, expect, afterEach, vi } from "vitest";
import { render, screen, cleanup, fireEvent, waitFor } from "@testing-library/preact";
import { JobDialog } from "./job-dialog";
import { api, type BackupJobWithApp } from "../api";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("verifies the job as it would be saved", async () => {
  vi.spyOn(api, "globalConfig").mockResolvedValue({ version: "0.1.0" });
  const verify = vi.spyOn(api, "verifyBackup").mockResolvedValue({ ok: true, message: "Bucket reached" });
  const editJob = {
    id: "j",
    app_id: "memos",
    destination_type: "remote",
    repository: "s3:https://h/own",
    password: "pw",
    s3_access_key: "AK",
  } as BackupJobWithApp;

  render(<JobDialog apps={[]} editJob={editJob} onClose={() => {}} onSaved={() => {}} />);
  fireEvent.input(screen.getByDisplayValue("AK"), { target: { value: "" } }); // saving keeps it
  fireEvent.click(screen.getByText("Verify"));

  expect(await screen.findByText("Bucket reached")).toBeTruthy();
  expect(verify).toHaveBeenCalledWith({
    id: "j",
    app_id: "memos",
    destination_type: "remote",
    repository: "s3:https://h/own",
    password: "pw",
    s3_access_key: "AK",
    s3_secret_key: undefined,
  });

  fireEvent.input(screen.getByDisplayValue("s3:https://h/own"), { target: { value: "s3:https://h/other" } });
  await waitFor(() => expect(screen.queryByText("Bucket reached")).toBeNull());
});
