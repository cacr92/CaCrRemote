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

const LETTER_SCAN: Record<string, number> = {
  KeyA: 0x1e,
  KeyB: 0x30,
  KeyC: 0x2e,
  KeyD: 0x20,
  KeyE: 0x12,
  KeyF: 0x21,
  KeyG: 0x22,
  KeyH: 0x23,
  KeyI: 0x17,
  KeyJ: 0x24,
  KeyK: 0x25,
  KeyL: 0x26,
  KeyM: 0x32,
  KeyN: 0x31,
  KeyO: 0x18,
  KeyP: 0x19,
  KeyQ: 0x10,
  KeyR: 0x13,
  KeyS: 0x1f,
  KeyT: 0x14,
  KeyU: 0x16,
  KeyV: 0x2f,
  KeyW: 0x11,
  KeyX: 0x2d,
  KeyY: 0x15,
  KeyZ: 0x2c,
};

const DIGIT_SCAN: Record<string, number> = {
  Digit1: 0x02,
  Digit2: 0x03,
  Digit3: 0x04,
  Digit4: 0x05,
  Digit5: 0x06,
  Digit6: 0x07,
  Digit7: 0x08,
  Digit8: 0x09,
  Digit9: 0x0a,
  Digit0: 0x0b,
};

const NAMED_SCAN: Record<string, number> = {
  Escape: 0x01,
  Backspace: 0x0e,
  Tab: 0x0f,
  Enter: 0x1c,
  CapsLock: 0x3a,
  Space: 0x39,
  Minus: 0x0c,
  Equal: 0x0d,
  BracketLeft: 0x1a,
  BracketRight: 0x1b,
  Backslash: 0x2b,
  Semicolon: 0x27,
  Quote: 0x28,
  Backquote: 0x29,
  Comma: 0x33,
  Period: 0x34,
  Slash: 0x35,
  IntlBackslash: 0x56,
  IntlRo: 0x73,
  IntlYen: 0x7d,
  KanaMode: 0x70,
  Convert: 0x79,
  NonConvert: 0x7b,
  Lang1: 0x72,
  Lang2: 0x71,
  ShiftLeft: 0x2a,
  ShiftRight: 0x36,
  ControlLeft: 0x1d,
  ControlRight: 0x1d,
  AltLeft: 0x38,
  AltRight: 0x38,
  MetaLeft: 0x5b,
  MetaRight: 0x5c,
  ContextMenu: 0x5d,
  F1: 0x3b,
  F2: 0x3c,
  F3: 0x3d,
  F4: 0x3e,
  F5: 0x3f,
  F6: 0x40,
  F7: 0x41,
  F8: 0x42,
  F9: 0x43,
  F10: 0x44,
  F11: 0x57,
  F12: 0x58,
  F13: 0x64,
  F14: 0x65,
  F15: 0x66,
  F16: 0x67,
  F17: 0x68,
  F18: 0x69,
  F19: 0x6a,
  F20: 0x6b,
  F21: 0x6c,
  F22: 0x6d,
  F23: 0x6e,
  F24: 0x76,
  PrintScreen: 0x37,
  ScrollLock: 0x46,
  Pause: 0x45,
  Insert: 0x52,
  Delete: 0x53,
  Home: 0x47,
  End: 0x4f,
  PageUp: 0x49,
  PageDown: 0x51,
  ArrowUp: 0x48,
  ArrowDown: 0x50,
  ArrowLeft: 0x4b,
  ArrowRight: 0x4d,
  NumLock: 0x45,
  NumpadEnter: 0x1c,
  NumpadDivide: 0x35,
  NumpadMultiply: 0x37,
  NumpadSubtract: 0x4a,
  NumpadAdd: 0x4e,
  NumpadDecimal: 0x53,
  Numpad0: 0x52,
  Numpad1: 0x4f,
  Numpad2: 0x50,
  Numpad3: 0x51,
  Numpad4: 0x4b,
  Numpad5: 0x4c,
  Numpad6: 0x4d,
  Numpad7: 0x47,
  Numpad8: 0x48,
  Numpad9: 0x49,
  NumpadEqual: 0x59,
  AudioVolumeMute: 0x20,
  AudioVolumeDown: 0x2e,
  AudioVolumeUp: 0x30,
  MediaTrackNext: 0x19,
  MediaTrackPrevious: 0x10,
  MediaStop: 0x24,
  MediaPlayPause: 0x22,
};

// Windows `LLKHF_EXTENDED` keys, whose scan code is prefixed with E0.
const EXTENDED = new Set([
  "ControlRight",
  "AltRight",
  "MetaLeft",
  "MetaRight",
  "ContextMenu",
  "PrintScreen",
  "Insert",
  "Delete",
  "Home",
  "End",
  "PageUp",
  "PageDown",
  "ArrowUp",
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "NumLock",
  "NumpadEnter",
  "NumpadDivide",
  "AudioVolumeMute",
  "AudioVolumeDown",
  "AudioVolumeUp",
  "MediaTrackNext",
  "MediaTrackPrevious",
  "MediaStop",
  "MediaPlayPause",
]);

export interface ScanCode {
  scanCode: number;
  extended: boolean;
}

// The Windows set-1 scan code for a physical `KeyboardEvent.code`, so the
// host can inject the key the layout expects; `null` for keys the browser
// reports without a physical identity.
export function scanCodeFor(code: string): ScanCode | null {
  const scanCode = LETTER_SCAN[code] ?? DIGIT_SCAN[code] ?? NAMED_SCAN[code];
  return scanCode === undefined ? null : { scanCode, extended: EXTENDED.has(code) };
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