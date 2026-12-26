import { describe, expect, it } from "vitest";
import { shellDisplayName } from "./useSystemInfo";

describe("shellDisplayName", () => {
  it("names the shell the active leaf runs, as a program name", () => {
    expect(shellDisplayName("C:\\Windows\\System32\\wsl.exe", "", "pwsh")).toBe(
      "wsl",
    );
    expect(shellDisplayName("/bin/zsh", null, "bash")).toBe("zsh");
  });

  it("falls back to the shell chosen in Settings", () => {
    expect(
      shellDisplayName(
        null,
        "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
        "cmd",
      ),
    ).toBe("pwsh");
  });

  it("falls back to the machine's default shell", () => {
    expect(shellDisplayName(null, "", "bash")).toBe("bash");
    expect(shellDisplayName(undefined, undefined, null)).toBeNull();
  });
});
