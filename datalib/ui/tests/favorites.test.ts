import { describe, expect, it } from "vitest";
import type { LibraryChild } from "@/api";
import { favoriteLink, favoritesFolder } from "@/views/favorites";

const FOLDER = "5036cc6d-b28b-4aa8-a364-a3c1fdf2cd19";
const LINK = "4400edde-50bb-4c45-966a-499e074b1e73";
const BRIDGE = "datalib:node/0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";
const entry = (uuid: string, label: string, target?: string): LibraryChild => ({
  name: `datalib:node/${uuid}`,
  label,
  has_children: false,
  home: true,
  ...(target ? { target } : {}),
});

describe("favorites as links in Home", () => {
  it("are kept in the folder of Home called Favorites, not a link of that name", () => {
    expect(favoritesFolder([entry(LINK, "Favorites", BRIDGE), entry(FOLDER, "Favorites")])).toBe(
      FOLDER,
    );
    expect(favoritesFolder([entry(FOLDER, "Away mission")])).toBeNull();
  });

  it("★ is the link that names what is shown", () => {
    expect(favoriteLink([entry(LINK, "bridge", BRIDGE)], BRIDGE)).toBe(LINK);
    expect(
      favoriteLink(
        [entry(LINK, "bridge", BRIDGE)],
        "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76",
      ),
    ).toBeNull();
  });
});
