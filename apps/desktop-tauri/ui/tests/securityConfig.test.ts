import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// The shell's security posture lives in JSON, so nothing type-checks it. These
// assertions fail the moment a CSP directive or capability is loosened.

const shellRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../../src-tauri");
const configuration = JSON.parse(readFileSync(resolve(shellRoot, "tauri.conf.json"), "utf8"));
const capability = JSON.parse(readFileSync(resolve(shellRoot, "capabilities/default.json"), "utf8"));

describe("Tauri security configuration", () => {
  it("keeps a restrictive content security policy", () => {
    const csp: string = configuration.app.security.csp;
    expect(csp).toContain("default-src 'self'");
    expect(csp).toContain("script-src 'self'");
    expect(csp).toContain("object-src 'none'");
    expect(csp).toContain("frame-ancestors 'none'");
    expect(csp).toContain("form-action 'none'");
    expect(csp).not.toContain("unsafe-eval");
    expect(configuration.app.security.freezePrototype).toBe(true);
  });

  it("grants capabilities only to the app windows", () => {
    expect(capability.windows).toEqual(["main", "session-*"]);
    expect(capability.permissions).toEqual([
      "core:default",
      "core:window:allow-set-fullscreen",
      "dialog:default",
    ]);
  });
});