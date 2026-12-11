import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../src/App";
import type { GallerySnapshot } from "../src/lib/types";
import { createMockApi } from "./testUtils";

const gallery: GallerySnapshot = {
  members: [
    {
      id: "123456789",
      group: "Work",
      hostName: "Desk",
      platform: "macOS",
      connectedAt: 1,
      preview: null,
      online: true,
    },
    {
      id: "987654321",
      group: "",
      hostName: "Laptop",
      platform: "Windows",
      connectedAt: 2,
      preview: null,
      online: null,
    },
  ],
  groups: ["Work"],
  wallIds: ["123456789", "987654321"],
  selected: ["123456789"],
  page: 0,
  capacity: 1,
  streamResolution: 2,
  streamFrameRate: 60,
  streamBandwidthMbps: 10,
};

describe("GalleryView", () => {
  it("renders member cards, pages and selection", async () => {
    const mock = createMockApi({ gallery_snapshot: gallery });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "设备墙" }));
    await waitFor(() => {
      expect(document.querySelectorAll(".gallery-card").length).toBe(1);
    });
    expect(document.querySelector("#gallery-count")?.textContent).toBe("2 · 1");
    expect(document.querySelector("#gallery-page")?.textContent).toBe("1 / 2");
    const deskName = gallery.members[0].hostName;
    const laptopName = gallery.members[1].hostName;
    expect(document.querySelector(".gallery-card strong")?.textContent).toBe(deskName);
    expect(document.querySelector("#gallery-group")?.textContent).toContain("Work");
    expect(document.querySelector<HTMLSelectElement>("#gallery-resolution")?.value).toBe(
      "2",
    );
    expect(document.querySelector<HTMLSelectElement>("#gallery-frame-rate")?.value).toBe(
      "3",
    );
    expect(document.querySelector<HTMLSelectElement>("#gallery-bandwidth")?.value).toBe(
      "2",
    );

    await user.click(screen.getByRole("button", { name: "下一页" }));
    await waitFor(() => {
      expect(document.querySelector("#gallery-page")?.textContent).toBe("2 / 2");
    });
    expect(screen.getByText(laptopName)).toBeInTheDocument();
    const pageCall = mock.calls.find((call) => call.command === "gallery_page");
    expect(pageCall?.args?.page).toBe(1);

    await user.click(screen.getByRole("button", { name: "全选" }));
    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "gallery_select_all")).toBe(true);
    });
    const selectAll = mock.calls.find((call) => call.command === "gallery_select_all");
    expect(selectAll?.args?.remoteIds).toEqual(["123456789", "987654321"]);
    expect(selectAll?.args?.selected).toBe(true);
  });

  it("opens a session window per selected device and closes them in a batch", async () => {
    const mock = createMockApi({
      gallery_snapshot: gallery,
      gallery_previews: { "123456789": "LIVEIMAGEDATA" },
      open_session_window: "session-1",
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "设备墙" }));
    await waitFor(() => {
      expect(document.querySelectorAll(".gallery-card").length).toBe(1);
    });

    await waitFor(() => {
      expect(document.querySelector(".gallery-preview img")?.getAttribute("src")).toBe(
        "data:image/png;base64,LIVEIMAGEDATA",
      );
    });

    await user.click(screen.getByRole("button", { name: "批量连接" }));
    await waitFor(() => {
      const call = mock.calls.find((entry) => entry.command === "open_session_window");
      expect(call?.args?.remoteId).toBe("123456789");
      expect(call?.args?.credential).toBe("");
    });

    await user.click(screen.getByRole("button", { name: "静音全部" }));
    await waitFor(() => {
      expect(
        mock.calls.some(
          (entry) => entry.command === "sessions_set_audio" && entry.args?.enabled === false,
        ),
      ).toBe(true);
    });

    await user.click(screen.getByRole("button", { name: "批量断开" }));
    await waitFor(() => {
      const call = mock.calls.find((entry) => entry.command === "sessions_close");
      expect(call?.args?.remoteIds).toEqual(["123456789"]);
    });
  });
});
