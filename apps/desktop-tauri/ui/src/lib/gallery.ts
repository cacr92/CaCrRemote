import type { GalleryMember, GallerySnapshot } from "./types";

export const GALLERY_FRAME_RATES = [0, 15, 30, 60, 120, 144];
export const GALLERY_BANDWIDTHS = [2, 5, 10, 20, 50, 100];

export interface GalleryMembers {
  members: Map<string, GalleryMember>;
  groups: Map<string, Set<string>>;
}

export function galleryMemberMap(
  snapshot: Pick<GallerySnapshot, "members">,
): GalleryMembers {
  const members = new Map<string, GalleryMember>();
  const groups = new Map<string, Set<string>>();
  for (const member of snapshot.members || []) {
    if (!members.has(member.id)) members.set(member.id, member);
    if (!groups.has(member.id)) groups.set(member.id, new Set());
    if (member.group) groups.get(member.id)?.add(member.group);
  }
  return { members, groups };
}

export function galleryVisibleIds(
  snapshot: Pick<GallerySnapshot, "wallIds">,
  groups: Map<string, Set<string>>,
  group: string,
): string[] {
  const ids = Array.isArray(snapshot.wallIds) ? snapshot.wallIds : [];
  if (group === "*") return ids;
  return ids.filter((id) => {
    const assigned = groups.get(id) || new Set<string>();
    return group === "" ? assigned.size === 0 : assigned.has(group);
  });
}

/** Capacity from the wall's box, capped like the C++ desk hub. */
export function galleryGeometry(wallWidth: number, wallHeight: number, gap: number): number {
  const cardWidth = 216;
  const cardHeight = Math.round((cardWidth * 9) / 16) + 130;
  const columns = Math.max(1, Math.floor((wallWidth + gap) / (cardWidth + gap)));
  const rows = Math.max(1, Math.floor((wallHeight + gap) / (cardHeight + gap)));
  return Math.min(48, columns * rows);
}

export function galleryPageCount(visibleCount: number, capacity: number): number {
  return Math.max(1, Math.ceil(visibleCount / Math.max(1, capacity)));
}

export function galleryPageIds(
  visible: string[],
  page: number,
  capacity: number,
): string[] {
  const size = Math.max(1, capacity);
  return visible.slice(page * size, (page + 1) * size);
}

export interface GalleryGroupOption {
  value: string;
  label: string;
}

export function galleryGroupOptions(
  snapshot: Pick<GallerySnapshot, "groups"> | null,
  current: string,
  t: (key: string) => string,
): { options: GalleryGroupOption[]; group: string } {
  const options: GalleryGroupOption[] = [
    { value: "*", label: t("全部设备") },
    { value: "", label: t("未分组") },
  ];
  for (const name of snapshot?.groups || []) options.push({ value: name, label: name });
  const group = options.some((option) => option.value === current) ? current : "*";
  return { options, group };
}

export function galleryIsRenameable(group: string): boolean {
  return group !== "*" && group !== "";
}

export function galleryAllSelected(visible: string[], selected: Set<string>): boolean {
  return visible.length > 0 && visible.every((id) => selected.has(id));
}
