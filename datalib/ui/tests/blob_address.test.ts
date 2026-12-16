import { describe, expect, it } from "vitest";
import { blobAddress, keyAt } from "../src/cards/blob_address";
import { renderDocument } from "../src/cards/renderDocument";

describe("an attachment's address", () => {
  // A renderer links an attachment its source's blob store holds at
  // `/data/<group>/<function>/blob/<hash>`, which the server answers
  // itself: the page must load it as written, from this origin.
  const address = `/data/mail/ingest/blob/${"ab".repeat(32)}`;
  it("reaches the page unchanged, as an image, a link and a player", () => {
    const md = `![scan](${address})\n\n[report](${address})\n\n<audio controls src="${address}"></audio>\n`;
    const div = document.createElement("div");
    div.innerHTML = renderDocument(md).html;
    expect(div.querySelector("img")?.getAttribute("src")).toBe(address);
    expect(div.querySelector("a")?.getAttribute("href")).toBe(address);
    expect(div.querySelector("audio")?.getAttribute("src")).toBe(address);
  });
});

describe("blobAddress", () => {
  const hash = "ab".repeat(32);
  it("keeps exactly an attachment's address, and nothing else under /data/", () => {
    expect(blobAddress(`/data/mail/ingest/blob/${hash}`)).toBe(`/data/mail/ingest/blob/${hash}`);
    for (const s of [
      `/data/mail/ingest/blob/${hash}/extra`,
      `/data/mail/blob/${hash}`,
      `/data/mail/ingest/blob/${hash.toUpperCase()}`,
      "/data/../api/config",
      `/data/%2e%2e/%2e%2e/api/blob/${hash}`,
      "/data/mail/ingest/other/x",
    ]) {
      expect(blobAddress(s), s).toBeNull();
    }
  });

  it("keeps exactly a part of a stored email, and nothing longer or shorter", () => {
    const part = "cd".repeat(32);
    const address = `/data/mail/ingest/blob/${hash}/part/${part}`;
    expect(blobAddress(address)).toBe(address);
    for (const s of [
      `/data/mail/ingest/blob/${hash}/part`,
      `/data/mail/ingest/blob/${hash}/part/`,
      `/data/mail/ingest/blob/${hash}/parts/${part}`,
      `/data/mail/ingest/blob/${hash}/part/${part}/`,
      `/data/mail/ingest/blob/${hash}/part/${part}/part/${part}`,
      `/data/mail/ingest/blob/${hash}/part/${part.toUpperCase()}`,
      `/data/mail/ingest/blob/${hash}/part/${part.slice(1)}`,
      `/data/mail/ingest/blob/${hash}/part/%2e%2e/%2e%2e/%2e%2e/%2e%2e/api/config`,
    ]) {
      expect(blobAddress(s), s).toBeNull();
    }
  });
});

describe("a file's key address", () => {
  // `datalib_blob_store::ref_address` writes the ref as one segment, every
  // byte but `A-Z a-z 0-9 - _ . ~` percent-encoded.
  const address =
    "/data/notion/ingest/ref/notion_attachments/https%3A%2F%2Ff.example%2Fa%20b%27s.png";
  it("reaches the page unchanged, and reads back to its key", () => {
    expect(blobAddress(address)).toBe(address);
    expect(keyAt(address)).toEqual({
      address,
      group: "notion",
      function: "ingest",
      edge: "notion_attachments",
      ref: "https://f.example/a b's.png",
    });
    const part = `${address}/part/${"cd".repeat(32)}`;
    expect(blobAddress(part)).toBe(part);
  });

  it("is kept only as written: one encoded segment, a lowercase edge", () => {
    for (const s of [
      "/data/notion/ingest/ref/notion_attachments/https://f.example/a.png",
      "/data/notion/ingest/ref/notion_attachments/a's.png",
      "/data/notion/ingest/ref/notion_attachments/%41",
      "/data/notion/ingest/ref/Notion/x",
      "/data/notion/ingest/ref/notion_attachments/",
      "/data/notion/ingest/ref/notion_attachments/x/part/zz",
      "/data/notion/%2e%2e/ref/notion_attachments/x",
    ]) {
      expect(keyAt(s), s).toBeNull();
    }
  });
});

describe("a reference that is not a blob-store address", () => {
  // A copy beside a page (`blobs/a.png`) and the route that served one
  // name nothing the server answers, so a body naming either loads
  // nothing.
  it("is dropped, relative or not", () => {
    for (const s of [
      "blobs/a.png",
      "./a.png",
      "../../api/config",
      "/applet/unified_grid_and_search_index/asset/u/blobs/a.png",
    ]) {
      expect(blobAddress(s), s).toBeNull();
    }
    const div = document.createElement("div");
    div.innerHTML = renderDocument("![old](blobs/a.png)\n").html;
    expect(div.querySelector("img")?.getAttribute("src") ?? null).toBeNull();
  });
});
