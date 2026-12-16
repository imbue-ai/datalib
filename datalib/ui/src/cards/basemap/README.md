# The places map's offline basemap

`natural_earth.json` is the land, the lakes and the land borders between
countries that the places card draws under its cells with no network, so
a map opened offline, or with OpenStreetMap turned off, still shows
where things are. The card loads it only when a map is first drawn
(`PlacesCard.ce.vue`).

It is made from [Natural Earth](https://www.naturalearthdata.com/)'s
vector data, which is in the public domain
(<https://www.naturalearthdata.com/about/terms-of-use/>), by
`scripts/natural_earth_basemap.py`, from these files in
`github.com/nvkelso/natural-earth-vector` at tag v5.1.2, commit
`f1890d9f152c896d250a77557a5751a93d494776`, under `geojson/`:

| file | sha256 |
|---|---|
| `ne_110m_land.geojson` | `9e0729ee253ca7d7a5c4ae9395fb1902264c5377c52e224d13dd85010e2835d9` |
| `ne_50m_land.geojson` | `e874b27a51d146452be360cafb3cc50c86001074a67d534113e6534682f9826b` |
| `ne_50m_lakes.geojson` | `d350b75978b26fe839b797c2c529b2fb8f47fb3983c03f4964e36d5df9378a52` |
| `ne_50m_admin_0_boundary_lines_land.geojson` | `2faac4f6b34386f3d21b6e018cf151f241f00e5c936d44dd17d7d9bfb147fa48` |

Each ring or line is a flat list of integers: its first point, then each
later point as the step from the one before, in hundredths of a degree
(about a kilometre). `decodeLine` in `placesMap.ts` reads it back.
