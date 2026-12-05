# SPDX-License-Identifier: Apache-2.0
import hashlib
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import publish
from evidence import CHECKS


class PublishTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.archive = Path(self.tmp.name) / 'image.tar'; self.archive.write_bytes(b'archive')
        self.digest = 'sha256:' + 'b' * 64
        self.audit = {'status': 'passed', 'revision': 'a' * 40, 'version': '1.5.0', 'digest': self.digest,
                      'archive_sha256': hashlib.sha256(b'archive').hexdigest(),
                      'platforms': {a: {'config': 'sha256:' + ('c' if a == 'amd64' else 'd') * 64} for a in ('amd64', 'arm64')}}
        self.source = {'status': 'passed', 'revision': self.audit['revision'], 'version': self.audit['version'], 'workflow_runs': [1]}
        self.receipts = {}
        for a in ('amd64', 'arm64'):
            common = {'status': 'passed', 'revision': self.audit['revision'], 'digest': self.digest, 'architecture': a, 'config': self.audit['platforms'][a]['config']}
            self.receipts[(a, 'container')] = dict(common, checks=list(CHECKS))
            self.receipts[(a, 'scan')] = dict(common, scanners=['vuln', 'secret'])
        self.calls = []

    def tearDown(self):
        self.tmp.cleanup()

    def invoke(self, binary, *args):
        self.calls.append(args)
        if args[:2] == ('tag', 'ls'):
            return '[]'
        if args[:2] == ('image', 'digest'):
            return self.digest
        return ''

    def test_publishes_verified_aliases(self):
        with patch.object(publish, 'invoke', self.invoke):
            result = publish.publish('regctl', self.archive, self.audit, self.receipts, self.source, True)
        self.assertEqual(result['tags'], ['1.5.0', '1.5', 'sha-' + 'a' * 40, 'latest'])
        self.assertEqual(sum(c[:2] == ('image', 'copy') for c in self.calls), 3)

    def test_existing_version_and_bad_evidence_never_import(self):
        with patch.object(publish, 'invoke', return_value='["1.5.0"]') as invoke:
            with self.assertRaises(ValueError):
                publish.publish('regctl', self.archive, self.audit, self.receipts, self.source, False)
            self.assertEqual(invoke.call_count, 1)
        self.archive.write_bytes(b'changed')
        with patch.object(publish, 'invoke') as invoke:
            with self.assertRaises(ValueError):
                publish.publish('regctl', self.archive, self.audit, self.receipts, self.source, False)
            invoke.assert_not_called()

    def test_previous_version_is_rechecked(self):
        calls = []
        def registry(binary, *args):
            calls.append(args)
            if args[:2] == ('tag', 'ls'):
                return '["1.4.0"]'
            if args[:2] == ('image', 'digest') and args[-1].endswith(':1.4.0'):
                return 'sha256:' + ('f' if sum(c[:2] == ('image', 'digest') and c[-1].endswith(':1.4.0') for c in calls) == 1 else 'e') * 64
            if args[:2] == ('image', 'digest'):
                return self.digest
            return ''
        with patch.object(publish, 'invoke', registry):
            with self.assertRaisesRegex(ValueError, 'previous tag'):
                publish.publish('regctl', self.archive, self.audit, self.receipts, self.source, False)

    def test_registry_errors_do_not_become_absence(self):
        with patch.object(publish, 'invoke', return_value='null'):
            with self.assertRaises(ValueError):
                publish.publish('regctl', self.archive, self.audit, self.receipts, self.source, False)


if __name__ == '__main__':
    unittest.main()
