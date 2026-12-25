import { existsSync } from "node:fs";
import { execFileSync } from "node:child_process";

const guid = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
const keys = [
  `HKLM\\SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\${guid}`,
  `HKLM\\SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\${guid}`,
  `HKCU\\SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\${guid}`,
];
const registry = keys.map((key) => {
  try {
    const output = execFileSync("reg", ["query", key, "/v", "pv"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
    return { key, value: output.match(/pv\s+REG_SZ\s+(.+)/i)?.[1]?.trim() ?? null };
  } catch {
    return { key, value: null };
  }
});
const candidates = [
  `${process.env.PROGRAMFILES ?? "C:\\Program Files"}\\Microsoft\\EdgeWebView\\Application`,
  `${process.env["PROGRAMFILES(X86)"] ?? "C:\\Program Files (x86)"}\\Microsoft\\EdgeWebView\\Application`,
  `${process.env.LOCALAPPDATA ?? ""}\\Microsoft\\EdgeWebView\\Application`,
];
const existingApplicationPaths = candidates.filter((path) => existsSync(path));
const available = registry.some(({ value }) => value) || existingApplicationPaths.length > 0;
console.log(JSON.stringify({ available, registry, existingApplicationPaths }, null, 2));
process.exitCode = available ? 0 : 2;
