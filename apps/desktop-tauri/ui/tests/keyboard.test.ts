import { describe, expect, it } from "vitest";
import {
  keyboardMode,
  sendsText,
  typedText,
  windowsImeTypingKey,
} from "../src/lib/keyboard";
import type { KeyModifiers } from "../src/lib/keyboard";

const plain: KeyModifiers = {
  shift: false,
  control: false,
  alt: false,
  altGraph: false,
  meta: false,
};

describe("keyboard layout policy", () => {
  it("picks the C++ layout mode from the remote platform", () => {
    expect(keyboardMode("macos", true)).toBe("text");
    expect(keyboardMode("windows", true)).toBe("windows-ime");
    expect(keyboardMode("android", true)).toBe("physical");
    expect(keyboardMode("macos", false)).toBe("physical");
  });

  it("maps only unmodified printable characters to text", () => {
    expect(typedText("a")).toBe("a");
    expect(typedText("你")).toBe("你");
    expect(typedText("Enter")).toBe("");
    expect(typedText(" ")).toBe("");
    expect(typedText("")).toBe("");
    expect(typedText("\u007f")).toBe("");
  });

  it("keeps Windows IME typing keys as key edges", () => {
    expect(windowsImeTypingKey("a", false)).toBe(true);
    expect(windowsImeTypingKey("A", true)).toBe(true);
    expect(windowsImeTypingKey("1", false)).toBe(true);
    expect(windowsImeTypingKey("1", true)).toBe(false);
    expect(windowsImeTypingKey("é", false)).toBe(false);
  });

  it("sends text only for layout characters", () => {
    expect(sendsText("text", "é", plain)).toBe(true);
    expect(sendsText("physical", "é", plain)).toBe(false);
    expect(sendsText("windows-ime", "a", plain)).toBe(false);
    expect(sendsText("windows-ime", "é", plain)).toBe(true);
    expect(sendsText("text", "€", { ...plain, control: true, alt: true, altGraph: true })).toBe(
      true,
    );
    expect(sendsText("text", "c", { ...plain, control: true })).toBe(false);
    expect(sendsText("text", "c", { ...plain, meta: true })).toBe(false);
    expect(sendsText("text", "c", { ...plain, alt: true })).toBe(false);
    expect(sendsText("text", "A", { ...plain, shift: true })).toBe(true);
  });
});