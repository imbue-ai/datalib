# Pictures for the photo fixtures

Six photographs from the Library of Congress, each with "no known
restrictions on publication", scaled to 400 px on the long side and
stripped of their metadata. The TNG Photos library
([`make_apple_photos_library.py`](../make_apple_photos_library.py))
draws them as the JPEGs Photos keeps of its photos, so the photos
applet and the `embed_images` step have real pictures to read. Each
file is named for its LoC record; the photo it stands in for is the
fixture's caption, not the record's.

| file | LoC record | title | rights | stands in for |
|---|---|---|---|---|
| `2017657484.jpg` | <https://www.loc.gov/item/2017657484/> | Paris. Grand Opera House. The Stairway (Photoglob Co., ca. 1890) | No known restrictions on publication. | Picard, ready room |
| `2018645157.jpg` | <https://www.loc.gov/item/2018645157/> | Electric Building at Night, Buffalo, N.Y. (ca. 1920) | No known restrictions on publication. | Data at ops |
| `2002735757.jpg` | <https://www.loc.gov/item/2002735757/> | Kitchen, New White House (Barnett McFee Clinedinst, 1902) | No known restrictions on publication. No renewal in Copyright office. | Troi, Ten Forward |
| `2015650821.jpg` | <https://www.loc.gov/item/2015650821/> | U.S.S. Washington - unique bow view (1921) | No known restrictions on publication. No renewal in Copyright office. | Worf, tactical |
| `2015651520.jpg` | <https://www.loc.gov/item/2015651520/> | Court, Palace Hotel, S.F., Cal. (I. W. Taber, ca. 1885) | No known restrictions on publication. | Data, San Francisco, 1893 |
| `2017659780.jpg` | <https://www.loc.gov/item/2017659780/> | Cannes. Le Monastère de St. Honorat (Photoglob Co., ca. 1890) | No known restrictions on publication. | Château Picard, La Barre, 1890 |

They came from the LoC's "Free to Use and Reuse" sets, by way of
`scripts/loc_photo_corpus.py`, which keeps only records whose rights
say "no known restrictions" or "public domain". To add one: pick from
that corpus, then

```sh
sips -Z 400 -s formatOptions 75 <original>.jpg --out tests/fixtures/loc_photos/<id>.jpg
exiftool -all= -overwrite_original tests/fixtures/loc_photos/<id>.jpg
```

and add its row here.
