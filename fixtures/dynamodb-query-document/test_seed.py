# SPDX-License-Identifier: Apache-2.0
"""Safety checks for the fictional DynamoDB Local fixture."""

import unittest

from seed import local_endpoint


class EndpointTests(unittest.TestCase):
    def test_only_literal_loopback_http_origin_is_accepted(self):
        self.assertEqual(local_endpoint("http://127.0.0.1:18085"), "http://127.0.0.1:18085/")
        for endpoint in (
            "http://localhost:18085/", "http://127.1:18085/", "http://192.0.2.1:18085/",
            "https://127.0.0.1:18085/", "http://127.0.0.1/", "http://127.0.0.1:18085/path",
            "http://127.0.0.1:18085/?x=y", "http://127.0.0.1:18085/#fragment",
            "http://user@127.0.0.1:18085/", "http://127.0.0.1:notaport/",
        ):
            with self.subTest(endpoint=endpoint), self.assertRaises(ValueError):
                local_endpoint(endpoint)


if __name__ == "__main__":
    unittest.main()
