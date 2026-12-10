import { describe, expect, it } from "vitest";
import {
  galleryAllSelected,
  galleryGeometry,
  galleryGroupOptions,
  galleryMemberMap,
  galleryPageCount,
  galleryPageIds,
  galleryVisibleIds,
} from "../src/lib/gallery";

const members = [
  { id: "123456789", group: "Work", hostName: "", platform: "", connectedAt: 0, preview: null, online: true },
  { id: "123456789", group: "Home", hostName: "", platform: "", connectedAt: 0, preview: null, online: true },
  { id: "987654321", group: "", hostName: "", platform: "", connectedAt: 0, preview: null, online: null },
];

describe("gallery membership", () => {
  it("deduplicates members and collects every group assignment", () => {
    const { members: byId, groups } = galleryMemberMap({ members });
    expect(byId.size).toBe(2);
    expect([...(groups.get("123456789") ?? new Set())].sort()).toEqual(["Home", "Work"]);
    expect((groups.get("987654321") ?? new Set()).size).toBe(0);
  });

  it("filters the visible ids for all, ungrouped and one group", () => {
    const { groups } = galleryMemberMap({ members });
    const wallIds = ["123456789", "987654321"];
    expect(galleryVisibleIds({ wallIds }, groups, "*")).toEqual(wallIds);
    expect(galleryVisibleIds({ wallIds }, groups, "")).toEqual(["987654321"]);
    expect(galleryVisibleIds({ wallIds }, groups, "Work")).toEqual(["123456789"]);
  });

  it("resets an unknown group to all devices", () => {
    const options = galleryGroupOptions({ groups: ["Work"] }, "Gone", (key) => key);
    expect(options.group).toBe("*");
    expect(options.options.map((option) => option.value)).toEqual(["*", "", "Work"]);
  });
});

describe("gallery geometry and paging", () => {
  it("fits cards into the wall and caps the page at 48", () => {
    expect(galleryGeometry(1040, 680, 12)).toBe(8);
    expect(galleryGeometry(0, 0, 12)).toBe(1);
    expect(galleryGeometry(5000, 5000, 12)).toBe(48);
  });

  it("computes page count and slices visible ids", () => {
    expect(galleryPageCount(0, 8)).toBe(1);
    expect(galleryPageCount(9, 8)).toBe(2);
    expect(galleryPageIds(["a", "b", "c"], 0, 2)).toEqual(["a", "b"]);
    expect(galleryPageIds(["a", "b", "c"], 1, 2)).toEqual(["c"]);
  });

  it("knows when every visible card is selected", () => {
    expect(galleryAllSelected(["a", "b"], new Set(["a", "b"]))).toBe(true);
    expect(galleryAllSelected(["a", "b"], new Set(["a"]))).toBe(false);
    expect(galleryAllSelected([], new Set())).toBe(false);
  });
});
