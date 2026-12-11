// Thin typed wrappers over the globals Tauri injects (`withGlobalTauri`).
// Tests provide their own implementation through `AppProvider`.

export interface TauriChannel {
  onmessage: ((payload: unknown) => void) | null;
}

export interface TauriEvent<T> {
  payload: T;
}

export type UnlistenFn = () => void;

export interface TauriWindow {
  isFullscreen(): Promise<boolean>;
  setFullscreen(value: boolean): Promise<void>;
}

export interface TauriApi {
  readonly available: boolean;
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
  listen<T>(event: string, handler: (event: TauriEvent<T>) => void): Promise<UnlistenFn>;
  createChannel(onMessage: (payload: unknown) => void): TauriChannel | null;
  currentWindow(): TauriWindow | null;
}

interface TauriChannelConstructor {
  new (): TauriChannel;
}

interface TauriGlobals {
  core?: {
    invoke?: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
    Channel?: TauriChannelConstructor;
  };
  event?: {
    listen?: <T>(event: string, handler: (event: TauriEvent<T>) => void) => Promise<UnlistenFn>;
  };
  window?: {
    getCurrentWindow?: () => TauriWindow;
  };
}

declare global {
  interface Window {
    __TAURI__?: TauriGlobals;
  }
}

function globals(): TauriGlobals | undefined {
  if (typeof window === "undefined") return undefined;
  return window.__TAURI__;
}

export function createTauriApi(): TauriApi {
  const api = globals();
  const invoke = api?.core?.invoke;
  const listen = api?.event?.listen;
  const Channel = api?.core?.Channel;
  const getCurrentWindow = api?.window?.getCurrentWindow;
  return {
    available: typeof invoke === "function",
    invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
      if (typeof invoke !== "function") {
        return Promise.reject(new Error("Tauri API unavailable"));
      }
      return invoke<T>(command, args);
    },
    listen<T>(event: string, handler: (event: TauriEvent<T>) => void): Promise<UnlistenFn> {
      if (typeof listen !== "function") {
        return Promise.resolve(() => undefined);
      }
      return listen<T>(event, handler);
    },
    createChannel(onMessage: (payload: unknown) => void): TauriChannel | null {
      if (typeof Channel !== "function") return null;
      const channel = new Channel();
      channel.onmessage = onMessage;
      return channel;
    },
    currentWindow(): TauriWindow | null {
      return typeof getCurrentWindow === "function" ? getCurrentWindow() : null;
    },
  };
}
