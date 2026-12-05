# SPDX-License-Identifier: Apache-2.0
import hashlib
import io
import tarfile
import unittest
from scan import scanner_binary


class ScannerTests(unittest.TestCase):
    def test_checksum_and_archive_shape(self):
        archive = io.BytesIO()
        with tarfile.open(fileobj=archive, mode='w:gz') as tar:
            info = tarfile.TarInfo('trivy'); info.size = 4
            tar.addfile(info, io.BytesIO(b'test'))
        raw = archive.getvalue()
        self.assertEqual(scanner_binary(raw, hashlib.sha256(raw).hexdigest()), b'test')
        with self.assertRaises(ValueError):
            scanner_binary(raw, '0' * 64)
        with self.assertRaises(tarfile.ReadError):
            scanner_binary(b'not tar', hashlib.sha256(b'not tar').hexdigest())


if __name__ == '__main__':
    unittest.main()
