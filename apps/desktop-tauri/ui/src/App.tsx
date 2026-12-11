import { createTauriApi } from "./lib/tauri";
import type { TauriApi } from "./lib/tauri";
import { AboutView } from "./components/AboutView";
import { ConnectView } from "./components/ConnectView";
import { FileBrowser } from "./components/FileBrowser";
import { GalleryDialogs } from "./components/GalleryDialogs";
import { GalleryView } from "./components/GalleryView";
import { SettingsView } from "./components/SettingsView";
import { SessionView } from "./components/SessionView";
import { Titlebar } from "./components/Titlebar";
import { Toast } from "./components/Toast";
import { AppProvider } from "./state/AppProvider";

export function App({ api }: { api?: TauriApi }) {
  const sessionWindow =
    typeof window !== "undefined" &&
    new URLSearchParams(window.location.search).has("sessionWindow");
  if (sessionWindow) {
    return (
      <AppProvider api={api ?? createTauriApi()}>
        <main className="session-window">
          <SessionView />
        </main>
        <FileBrowser />
        <Toast />
      </AppProvider>
    );
  }
  return (
    <AppProvider api={api ?? createTauriApi()}>
      <Titlebar />
      <main>
        <ConnectView />
        <GalleryView />
        <SettingsView />
        <AboutView />
      </main>
      <FileBrowser />
      <GalleryDialogs />
      <Toast />
    </AppProvider>
  );
}
