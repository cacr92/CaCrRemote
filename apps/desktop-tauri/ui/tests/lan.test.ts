import { describe, expect, it } from "vitest";
import { buildConnectionLink, parseConnectionLink } from "../src/lib/lan";

describe("connection link", () => {
  it("builds and parses an IPv4 link", () => {
    const link = buildConnectionLink("192.168.1.10", 52888, "ABC123");
    expect(link).toBe("cacr://192.168.1.10:52888?p=ABC123");
    expect(parseConnectionLink(link)).toEqual({
      address: "192.168.1.10",
      port: 52888,
      password: "ABC123",
    });
  });

  it("brackets IPv6 hosts and strips the brackets back on parse", () => {
    const link = buildConnectionLink("fe80::1", 52888, "ABC123");
    expect(link).toBe("cacr://[fe80::1]:52888?p=ABC123");
    expect(parseConnectionLink(link)).toEqual({
      address: "fe80::1",
      port: 52888,
      password: "ABC123",
    });
  });

  it("trims surrounding whitespace", () => {
    expect(parseConnectionLink("  cacr://10.0.0.5:6001?p=Zx9Y8w  ")).toEqual({
      address: "10.0.0.5",
      port: 6001,
      password: "Zx9Y8w",
    });
  });

  it("rejects malformed links", () => {
    expect(parseConnectionLink("")).toBeNull();
    expect(parseConnectionLink("192.168.1.10:52888")).toBeNull();
    expect(parseConnectionLink("cacr://192.168.1.10:52888")).toBeNull();
    expect(parseConnectionLink("cacr://192.168.1.10:52888?p=abc")).toBeNull();
    expect(parseConnectionLink("cacr://192.168.1.10:0?p=ABC123")).toBeNull();
    expect(parseConnectionLink("cacr://192.168.1.10:70000?p=ABC123")).toBeNull();
  });
});
