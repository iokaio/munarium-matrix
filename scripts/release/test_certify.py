# SPDX-License-Identifier: Apache-2.0
import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import certify


class CertificationTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.audit = {'status': 'passed', 'revision': 'a' * 40, 'version': '1.5.0', 'digest': 'sha256:' + 'b' * 64,
                      'platforms': {'amd64': {'config': 'sha256:' + 'c' * 64, 'image': 'image:test'}}}
        (self.root / 'audit.json').write_text(json.dumps(self.audit), encoding='utf-8')
        self.calls = []

    def tearDown(self):
        self.tmp.cleanup()

    def docker(self, *args, check=True):
        self.calls.append(args)
        if args[:2] == ('image', 'inspect'):
            return SimpleNamespace(returncode=0, stdout=self.audit['platforms']['amd64']['config'])
        if args[0] == 'port':
            return SimpleNamespace(returncode=0, stdout='127.0.0.1:1234')
        if args[0] == 'run' and '--entrypoint' in args:
            return SimpleNamespace(returncode=1, stdout='')
        return SimpleNamespace(returncode=0, stdout='')

    def request(self, url, **kwargs):
        if url.endswith('/version'):
            return b'{"version":"1.5.0"}'
        if url.endswith('/openapi.json'):
            return b'{"info":{"version":"1.5.0"}}'
        return b'crm'

    def test_six_checks_and_cleanup(self):
        with patch.object(certify, 'docker', self.docker), patch.object(certify, 'request', self.request):
            certify.certify('amd64', self.root, self.root / 'result.json')
        result = json.loads((self.root / 'result.json').read_text())
        self.assertEqual(len(result['checks']), 6)
        self.assertEqual(sum(c[:2] == ('rm', '-fv') for c in self.calls), 2)
        self.assertTrue(any(c[:2] == ('network', 'rm') for c in self.calls))

    def test_pulled_image_is_checked_without_loading_archive(self):
        with patch.object(certify, "docker", self.docker), patch.object(certify, "request", self.request):
            certify.certify("amd64", self.root, self.root / "result.json", "example@sha256:123")
        self.assertFalse(any(c[0] == "load" for c in self.calls))
        self.assertTrue(any(c[:2] == ("image", "inspect") and c[2] == "example@sha256:123" for c in self.calls))

    def test_bad_config_prevents_receipt_and_cleans_up(self):
        def invalid(*args, **kwargs):
            if args[:2] == ('image', 'inspect'):
                return SimpleNamespace(returncode=0, stdout='sha256:wrong')
            return self.docker(*args, **kwargs)
        (self.root / "result.json").write_text("stale", encoding="utf-8")
        with patch.object(certify, 'docker', invalid):
            with self.assertRaises(ValueError):
                certify.certify('amd64', self.root, self.root / 'result.json')
        self.assertFalse((self.root / 'result.json').exists())
        self.assertTrue(any(c[:2] == ('network', 'rm') for c in self.calls))


if __name__ == '__main__':
    unittest.main()
