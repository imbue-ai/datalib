"""The offline basemap's encoding: what the places card decodes."""

import unittest

from natural_earth_basemap import encode_layer, encode_line


class EncodeTest(unittest.TestCase):
    def test_a_line_is_its_first_point_then_steps(self) -> None:
        self.assertEqual(
            encode_line(
                [[-122.5, 37.75], [-122.4, 37.8], [-122.401, 37.799], [-122.3, 37.8]]
            ),
            # The third point rounds onto the second, so it goes.
            [-12250, 3775, 10, 5, 10, 0],
        )

    def test_every_ring_of_a_multipolygon_and_no_degenerate_one(self) -> None:
        square = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]]
        speck = [[5.0, 5.0], [5.001, 5.0], [5.0, 5.001]]
        collection = {
            "features": [
                {
                    "geometry": {
                        "type": "MultiPolygon",
                        "coordinates": [[square], [speck]],
                    }
                },
                {
                    "geometry": {
                        "type": "LineString",
                        "coordinates": [[0.0, 0.0], [0.5, 0.5]],
                    }
                },
            ]
        }
        self.assertEqual(
            encode_layer(collection),
            [[0, 0, 100, 0, 0, 100, -100, -100], [0, 0, 50, 50]],
        )


if __name__ == "__main__":
    unittest.main()
