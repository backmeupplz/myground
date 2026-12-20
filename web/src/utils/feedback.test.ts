import { describe, it, expect, afterEach, vi } from "vitest";
import { browserName, feedbackMail, sendFeedback } from "./feedback";

declare const __APP_VERSION__: string;

afterEach(() => {
  document.body.innerHTML = "";
  vi.restoreAllMocks();
});

describe("feedback email", () => {
  // The same text as src/feedback.rs's test.
  it("matches the CLI's", () => {
    const f = feedbackMail({ platform: "CLI", version: "0.1.119", os: "Ubuntu 24.04.1 LTS", device: "x86_64", language: "en-US" });
    expect(f.subject).toBe("MyGround feedback (CLI 0.1.119)");
    expect(f.body).toBe("\n\n--\nApp: MyGround CLI 0.1.119\nSystem: Ubuntu 24.04.1 LTS\nDevice: x86_64\nLanguage: en-US\n");
    expect(f.url).toBe(
      "mailto:support@borodutch.com?subject=MyGround%20feedback%20%28CLI%200.1.119%29&body=%0D%0A%0D%0A--%0D%0AApp%3A%20MyGround%20CLI%200.1.119%0D%0ASystem%3A%20Ubuntu%2024.04.1%20LTS%0D%0ADevice%3A%20x86_64%0D%0ALanguage%3A%20en-US%0D%0A",
    );
    expect(f.text).toBe("To: support@borodutch.com\nSubject: MyGround feedback (CLI 0.1.119)\n\nApp: MyGround CLI 0.1.119\nSystem: Ubuntu 24.04.1 LTS\nDevice: x86_64\nLanguage: en-US\n");
    const web = feedbackMail({ platform: "Web", os: "Firefox 133 on Linux", language: "fr" });
    expect(web.subject).toBe("MyGround feedback (Web)");
    expect(web.url).toBe("mailto:support@borodutch.com?subject=MyGround%20feedback%20%28Web%29&body=%0D%0A%0D%0A--%0D%0AApp%3A%20MyGround%20Web%0D%0ASystem%3A%20Firefox%20133%20on%20Linux%0D%0ALanguage%3A%20fr%0D%0A");
  });

  it("names browsers", () => {
    expect(browserName("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")).toBe("Chrome 131 on macOS");
    expect(browserName("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0")).toBe("Edge 131 on Windows");
    expect(browserName("Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0")).toBe("Firefox 133 on Linux");
    expect(browserName("Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1")).toBe("Safari 18 on iOS");
    expect(browserName("Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1")).toBe("Chrome 131 on iOS");
    expect(browserName("Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36")).toBe("Chrome 131 on Android");
  });

  it("opens the mailto link with this version and only app, browser and language, then offers a copy", async () => {
    let href = "";
    vi.spyOn(window, "open").mockImplementation((url) => ((href = String(url)), null));
    vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0");
    sendFeedback();
    expect(__APP_VERSION__).toMatch(/^\d+\.\d+\.\d+$/);
    expect(href).toContain(`subject=MyGround%20feedback%20%28Web%20${__APP_VERSION__}%29`);
    const body = decodeURIComponent(href.split("&body=")[1]);
    expect(body).toContain("System: Firefox 133 on Linux\r\n");
    expect(body.split("\r\n").filter((l) => l.includes(": ")).map((l) => l.split(":")[0])).toEqual(["App", "System", "Language"]);
    // Plain HTTP has no navigator.clipboard: the copy still works through execCommand.
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
    const exec = vi.fn(() => true);
    document.execCommand = exec;
    const copyButton = document.querySelector<HTMLButtonElement>("#feedback-toast button")!;
    copyButton.focus();
    copyButton.click();
    await vi.waitFor(() => expect(document.getElementById("feedback-toast")!.textContent).toContain("Copied. Send them to support@borodutch.com."));
    expect(exec).toHaveBeenCalledWith("copy");
    // The textarea took the focus to copy; it came back, so the new toast keeps the keyboard.
    expect(document.getElementById("feedback-toast")!.contains(document.activeElement)).toBe(true);
    // The close button takes it away.
    document.querySelector<HTMLButtonElement>('#feedback-toast button[title="Close"]')!.click();
    expect(document.getElementById("feedback-toast")).toBeNull();
  });

  it("leaves the focus where it was, keeps it in the toast after Copy and gives it back on Escape", async () => {
    vi.spyOn(window, "open").mockReturnValue(null);
    Object.defineProperty(navigator, "clipboard", { value: { writeText: async () => {} }, configurable: true });
    const opener = document.body.appendChild(document.createElement("button"));
    opener.focus();
    sendFeedback();
    expect(document.activeElement).toBe(opener);
    const copyButton = document.querySelector<HTMLButtonElement>("#feedback-toast button")!;
    copyButton.focus();
    copyButton.click();
    await vi.waitFor(() => expect(document.getElementById("feedback-toast")!.textContent).toContain("Copied."));
    expect(document.getElementById("feedback-toast")!.contains(document.activeElement)).toBe(true);
    document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(document.getElementById("feedback-toast")).toBeNull();
    expect(document.activeElement).toBe(opener);
  });
});
