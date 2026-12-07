"""What `loc_photo_corpus.py` reads from a Library of Congress record: which
photos it keeps, the date and place it writes into each, and the queries it
expects them to answer. A wrong one puts a photo on the wrong day or in the
wrong county, and Apple Photos shows it there without complaint."""

import unittest
from typing import Any

from loc_photo_corpus import (
    caption,
    exif_tags,
    known_date,
    person,
    photo,
    pick,
    queries,
)


def record(**over: Any) -> dict[str, Any]:
    base: dict[str, Any] = {
        "Id": "http://www.loc.gov/item/2369041501/",
        "Url": "https://www.loc.gov/item/2369041501/",
        "Title": "[Captain Picard on the bridge, facing right]",
        "Date": "2369",
        "Date_text": "2369 Apr. 15.",
        "Original_format": ["Photo, print, drawing"],
        "Rights": ["<p>No known restrictions on publication.</p>"],
        "Set": ["Starships"],
        "Subjects": ["bridges (starship)"],
        "Subject_headings": [
            "Picard, Jean-Luc,--2305-",
            "Enterprise (Starship)--2360-2370",
        ],
        "Creators": [{"Name": "Data, photographer", "Role": "photographer"}],
        "Location": [
            {
                "Full_name": "Greene County, Illinois, United States",
                "Coordinates": [39.36, -90.39],
                "Address": {
                    "county": "Greene County",
                    "state": "Illinois",
                    "country": "United States",
                },
            },
            {
                "Full_name": "Greene County, Georgia, United States",
                "Coordinates": [33.55, -83.17],
                "Address": {
                    "county": "Greene County",
                    "state": "Georgia",
                    "country": "United States",
                },
            },
            {
                "Full_name": "Paris, Ile-de-France, Metropolitan France, France",
                "Coordinates": [48.85, 2.35],
                "Address": {
                    "city": "Paris",
                    "state": "Ile-de-France",
                    "country": "France",
                },
            },
        ],
    }
    return {**base, **over}


class KnownDate(unittest.TestCase):
    def test_month_and_day_come_from_the_text_when_the_date_is_a_year(self) -> None:
        self.assertEqual(known_date("1900", "[1900 Oct. 10]"), "1900-10-10")
        self.assertEqual(known_date("1865", "[1865 March]"), "1865-03")
        self.assertEqual(known_date("1888", "c1888 Oct. 3"), "1888-10-03")

    def test_text_naming_another_year_or_no_month_is_ignored(self) -> None:
        self.assertEqual(known_date("1890", "[between ca. 1890 and ca. 1900]"), "1890")
        self.assertEqual(known_date("1861", "Augst. [18]61."), "1861")
        self.assertEqual(known_date("1913", "1912 May."), "1913")

    def test_a_full_date_wins_over_the_text(self) -> None:
        self.assertEqual(known_date("1864-02-22", "1864 Feb."), "1864-02-22")

    def test_a_date_that_is_not_one_is_refused(self) -> None:
        self.assertIsNone(known_date("Documentation compiled after 1968", ""))
        self.assertIsNone(known_date("192?", ""))


class Record(unittest.TestCase):
    def test_a_photo_takes_its_most_specific_place(self) -> None:
        p, _ = photo(record(), "2369041501_1.jpg")
        assert p is not None
        self.assertEqual(
            p.place.name, "Paris, Ile-de-France, Metropolitan France, France"
        )
        self.assertEqual(len(p.places), 3)

    def test_a_tie_on_specificity_keeps_the_first_listed(self) -> None:
        p, _ = photo(record(Location=record()["Location"][:2]), "x.jpg")
        assert p is not None
        self.assertEqual(p.place.name, "Greene County, Illinois, United States")

    def test_what_is_left_out_says_why(self) -> None:
        cases = {
            "not a photo, print or drawing": record(Original_format=["Map"]),
            "rights not stated as free": record(
                Rights=["Rights status not evaluated."]
            ),
            "no date to the day, month or year": record(
                Date="[no date recorded on caption card]"
            ),
            "no place with coordinates": record(Location=[{"Full_name": "Risa"}]),
        }
        for why, rec in cases.items():
            self.assertEqual(photo(rec, "x.jpg"), (None, why))
        self.assertEqual(photo(record(), None), (None, "no image in the package"))

    def test_people_are_headings_with_life_dates_and_places_are_not(self) -> None:
        self.assertEqual(person("Picard, Jean-Luc,--2305-"), "Jean-Luc Picard")
        self.assertEqual(person("Lincoln, Abraham,--1809-1865"), "Abraham Lincoln")
        self.assertIsNone(person("Fuji, Mount (Japan)--1850-1860"))
        self.assertIsNone(person("Enterprise (Starship)--2360-2370"))

    def test_a_catalogers_brackets_leave_the_caption(self) -> None:
        self.assertEqual(
            caption("[Riker playing trombone] / photo by Data."),
            "Riker playing trombone / photo by Data",
        )


class Tags(unittest.TestCase):
    def test_south_and_west_are_written_as_refs_not_signs(self) -> None:
        p, _ = photo(
            record(
                Location=[
                    {
                        "Full_name": "Lima, Peru",
                        "Coordinates": [-12.05, -77.04],
                        "Address": {"city": "Lima"},
                    }
                ]
            ),
            "x.jpg",
        )
        assert p is not None
        t = exif_tags(p, "x.jpg")
        self.assertEqual((t["GPS:GPSLatitude"], t["GPS:GPSLatitudeRef"]), (12.05, "S"))
        self.assertEqual(
            (t["GPS:GPSLongitude"], t["GPS:GPSLongitudeRef"]), (77.04, "W")
        )
        self.assertEqual(t["EXIF:DateTimeOriginal"], "2369:04:15 12:00:00")
        self.assertEqual(t["XMP-photoshop:DateCreated"], "2369-04-15")


class Picking(unittest.TestCase):
    def test_a_small_cut_takes_from_every_set_in_turn(self) -> None:
        recs = [
            record(Id=f"http://www.loc.gov/item/{s}{i}/", Set=[s])
            for s in "ABC"
            for i in range(5)
        ]
        photos = [p for r in recs if (p := photo(r, "x.jpg")[0]) is not None]
        chosen = pick(photos, 4)
        self.assertEqual(sorted(p.sets[0] for p in chosen), ["A", "A", "B", "C"])
        self.assertEqual(len(pick(photos, None)), 15)


class Queries(unittest.TestCase):
    def test_a_person_and_a_city_expect_every_photo_of_them(self) -> None:
        a, _ = photo(record(Id="http://www.loc.gov/item/1/"), "1.jpg")
        b, _ = photo(
            record(Id="http://www.loc.gov/item/2/", Title="Picard in Paris"), "2.jpg"
        )
        assert a is not None and b is not None
        qs = queries([a, b])
        self.assertIn(
            {"q": "Jean-Luc Picard", "style": "person", "expect": ["1", "2"]}, qs
        )
        self.assertIn(
            {"q": "photos taken in Paris", "style": "place", "expect": ["1", "2"]}, qs
        )
        self.assertIn({"q": "Picard in Paris", "style": "caption", "expect": ["2"]}, qs)


if __name__ == "__main__":
    unittest.main()
