// Avoid mounting the application's theme/provider infrastructure in the isolated ChatPane probe.
export function useTerminalFont() { return { fontFamily: "monospace", fontSize: 14, fontWeight: 400 }; }
