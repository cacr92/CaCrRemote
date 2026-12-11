import { readFileSync, readdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// The UI and the Tauri shell only meet through command names. Nothing else
// type-checks that contract, so a renamed command fails at runtime instead.

const uiRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const shellSource = resolve(uiRoot, "../src-tauri/src/lib.rs");

function registeredCommands(): Set<string> {
  const source = readFileSync(shellSource, "utf8");
  const block = source.match(/generate_handler!\[([\s\S]*?)\]\)/);
  if (!block) throw new Error(`generate_handler! not found in ${shellSource}`);
  return new Set(
    block[1]
      .split(",")
      .map((entry) => entry.trim())
      .filter(Boolean)
      .map((entry) => entry.split("::").pop() as string),
  );
}

function invokedCommands(): Set<string> {
  const commands = new Set<string>();
  for (const file of readdirSync(join(uiRoot, "src"), { recursive: true }) as string[]) {
    if (!/\.(ts|tsx)$/.test(file)) continue;
    const source = readFileSync(join(uiRoot, "src", file), "utf8");
    for (const match of source.matchAll(/invoke(?:<[^>]*>)?\("([a-z_]+)"/g)) {
      commands.add(match[1]);
    }
  }
  return commands;
}

describe("Tauri command contract", () => {
  it("registers every command the UI invokes", () => {
    const registered = registeredCommands();
    expect(registered.size).toBeGreaterThan(50);

    const missing = [...invokedCommands()].filter((command) => !registered.has(command));
    expect(missing).toEqual([]);
  });

  it("finds the invocations it is meant to check", () => {
    expect(invokedCommands().size).toBeGreaterThan(50);
  });
});