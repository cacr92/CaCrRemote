// Keyboard layout policy from `features/input/keyboard_controller.cpp`: the
// remote OS decides whether a printable key travels as text or as a key edge.

export type KeyboardMode = "physical" | "text" | "windows-ime";

export function keyboardMode(platform: string, textInput: boolean): KeyboardMode {
  if (!textInput) return "physical";
  if (platform === "windows") return "windows-ime";
  if (platform === "macos") return "text";
  return "physical";
}

// The layout-resolved character a key press types, or "" for a key edge.
export function typedText(key: string): string {
  const characters = Array.from(key);
  if (characters.length !== 1) return "";
  const code = characters[0].codePointAt(0) ?? 0;
  if (code <= 0x20 || (code >= 0x7f && code <= 0x9f)) return "";
  if (code >= 0xf700 && code <= 0xf8ff) return "";
  return characters[0];
}

// `WindowsImeTypingKey`: keys the host's own IME composes from, so they still
// travel as key edges instead of text.
export function windowsImeTypingKey(character: string, shift: boolean): boolean {
  if (!shift && character >= "a" && character <= "z") return true;
  if (shift && character >= "A" && character <= "Z") return true;
  if (shift) return false;
  if (character >= "0" && character <= "9") return true;
  return ";=,-.'".includes(character);
}

export interface KeyModifiers {
  shift: boolean;
  control: boolean;
  alt: boolean;
  altGraph: boolean;
  meta: boolean;
}

// True when this key press is typed as text rather than as a key edge.
export function sendsText(mode: KeyboardMode, key: string, modifiers: KeyModifiers): boolean {
  const text = typedText(key);
  if (!text || modifiers.meta) return false;
  // AltGr reports Ctrl+Alt on Windows, but types a layout character.
  if (!modifiers.altGraph && (modifiers.control || modifiers.alt)) return false;
  if (mode === "text") return true;
  if (mode === "windows-ime") return !windowsImeTypingKey(text, modifiers.shift);
  return false;
}