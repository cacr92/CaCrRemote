import { AnnouncementsView } from "./AnnouncementsView";
import { HostView } from "./HostView";
import { IdentityPanel } from "./IdentityPanel";
import { LanHostView } from "./LanHostView";
import { RecentConnectionsView } from "./RecentConnectionsView";
import { SessionView } from "./SessionView";
import { TransfersView } from "./TransfersView";
import { TrustedDevicesView } from "./TrustedDevicesView";
import { useApp } from "../state/AppContext";

export function ConnectView() {
  const { view } = useApp();
  return (
    <section id="view-connect" className={"view" + (view === "connect" ? " is-active" : "")}>
      <IdentityPanel />
      <SessionView />
      <HostView />
      <LanHostView />
      <TransfersView />
      <AnnouncementsView />
      <RecentConnectionsView />
      <TrustedDevicesView />
    </section>
  );
}
