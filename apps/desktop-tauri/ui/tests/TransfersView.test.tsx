import { render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { App } from "../src/App";
import type { FileTransferDto } from "../src/lib/types";
import { createMockApi } from "./testUtils";

const transfers: FileTransferDto[] = [
  { id: 1, remote: "Desk", name: "report.pdf", total: 100, received: 100, status: "completed" },
  { id: 2, remote: "Desk", name: "photo.jpg", total: 200, received: 50, status: "active" },
  { id: 3, remote: "Laptop", name: "archive.zip", total: 300, received: 10, status: "failed" },
  { id: 4, remote: "Laptop", name: "movie.mkv", total: 400, received: 40, status: "cancelled" },
];

describe("TransfersView", () => {
  it("renders the empty state before anything arrives", async () => {
    const mock = createMockApi({ file_transfers: [] });
    render(<App api={mock.api} />);

    await waitFor(() => {
      expect(screen.getByText("暂无接收的文件")).toBeInTheDocument();
    });
    expect(document.querySelector("#file-transfer-count")?.textContent).toBe("");
  });

  it("renders every transfer with its own status and progress", async () => {
    const mock = createMockApi({ file_transfers: transfers });
    render(<App api={mock.api} />);

    await waitFor(() => {
      expect(document.querySelectorAll(".transfer-row").length).toBe(4);
    });
    expect(document.querySelector("#file-transfer-count")?.textContent).toBe("4");
    expect(screen.getByText("report.pdf")).toBeInTheDocument();
    const rows = [...document.querySelectorAll(".transfer-row")];
    const status = (index: number) =>
      rows[index].querySelector(".transfer-status")?.textContent;

    expect(status(0)).toBe("已完成");
    expect(status(1)).toBe("正在接收 25%");
    expect(status(2)).toBe("失败");
    expect(status(3)).toBe("已取消");
    expect(rows[0].querySelector(".transfer-status")?.className).toContain("is-completed");
  });

  it("treats a transfer without a known total as 0%", async () => {
    const mock = createMockApi({
      file_transfers: [
        { id: 9, remote: "Desk", name: "stream.bin", total: 0, received: 12, status: "active" },
      ],
    });
    render(<App api={mock.api} />);

    await waitFor(() => {
      const status = document.querySelector(".transfer-status")?.textContent;
      expect(status).toBe("正在接收 0%");
    });
  });
});