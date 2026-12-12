export const DEFAULT_LAN_PORT = 52888;

export function normalizeLanPassword(value: string): string {
  return value.trim();
}

export function isValidLanPassword(value: string): boolean {
  return /^[A-Za-z0-9]{6}$/.test(value.trim());
}

/** Empty input means "use the default port"; invalid input returns null. */
export function parseLanPort(value: string): number | null {
  const trimmed = value.trim();
  if (!trimmed) return DEFAULT_LAN_PORT;
  if (!/^\d+$/.test(trimmed)) return null;
  const port = Number(trimmed);
  return port >= 1 && port <= 65535 ? port : null;
}

export interface LanRecentTarget {
  address: string;
  port: number;
}

/** Direct connections are stored as `lan-<address>-<port>`. */
export function parseLanRecentId(remoteId: string): LanRecentTarget | null {
  if (!remoteId.startsWith("lan-")) return null;
  const remainder = remoteId.slice(4);
  const separator = remainder.lastIndexOf("-");
  if (separator <= 0) return null;
  const address = remainder.slice(0, separator);
  const portText = remainder.slice(separator + 1);
  if (!address || !/^\d+$/.test(portText)) return null;
  const port = parseLanPort(portText);
  return port === null ? null : { address, port };
}

/** Incoming (被控) records are informational and cannot be dialed. */
export function isIncomingRecord(kind: string): boolean {
  return kind === "incoming_cloud" || kind === "incoming_lan";
}

/** Bundles the three LAN connection fields into a single paste-able token. */
export interface ConnectionLink {
  address: string;
  port: number;
  password: string;
}

/**
 * Builds `cacr://<host>:<port>?p=<password>`. IPv6 hosts are bracketed so the
 * link stays a valid URI; the password is always the 6-char LAN password.
 */
export function buildConnectionLink(
  address: string,
  port: number,
  password: string,
): string {
  const host =
    address.includes(":") && !address.startsWith("[")
      ? `[${address}]`
      : address;
  return `cacr://${host}:${port}?p=${password}`;
}

/** Parses a `cacr://` connection link; null when the text is not a valid link. */
export function parseConnectionLink(text: string): ConnectionLink | null {
  const trimmed = text.trim();
  const match = /^cacr:\/\/(.+):(\d+)\?p=([A-Za-z0-9]{6})$/.exec(trimmed);
  if (!match) return null;
  const rawHost = match[1];
  // IPv6 hosts are bracketed in the link; strip them back for the address field.
  const address =
    rawHost.startsWith("[") && rawHost.endsWith("]")
      ? rawHost.slice(1, -1)
      : rawHost;
  if (!address || address.includes(" ")) return null;
  const port = parseLanPort(match[2]);
  if (port === null) return null;
  return { address, port, password: match[3] };
}