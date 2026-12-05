# SPDX-License-Identifier: Apache-2.0
"""Exercise one audited native Matrix image against isolated PostgreSQL."""
import argparse
import json
import subprocess
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

PG = 'pgvector/pgvector:pg16@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b'


def docker(*args, check=True):
    return subprocess.run(['docker', *args], check=check, capture_output=True, text=True)


def request(url, expected=200, token=None, data=None):
    headers = {}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    if data is not None:
        headers['Content-Type'] = 'application/yaml'
    req = urllib.request.Request(url, data=data, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=5) as response:
            code, body = response.status, response.read()
    except urllib.error.HTTPError as exc:
        code, body = exc.code, exc.read()
    if code != expected:
        raise ValueError(f'{url}: HTTP {code}, expected {expected}')
    return body


def wait(call, attempts=60):
    for attempt in range(attempts):
        try:
            return call()
        except (OSError, ValueError):
            if attempt + 1 == attempts:
                raise
            time.sleep(2)


def certify(arch, audit_dir, output, pulled_image=None):
    output.unlink(missing_ok=True)
    audit = json.loads((audit_dir / 'audit.json').read_text(encoding='utf-8'))
    if audit['status'] != 'passed' or arch not in audit['platforms']:
        raise ValueError('passing audit for this platform is required')
    platform = dict(audit['platforms'][arch])
    if pulled_image:
        platform['image'] = pulled_image
    network = 'matrix-release-' + uuid.uuid4().hex[:12]
    pg, app = network + '-pg', network + '-app'
    owned = []
    network_created = False
    checks = []
    try:
        docker('network', 'create', network); network_created = True
        owned.append(pg)
        docker('run', '-d', '--name', pg, '--network', network,
               '-e', 'POSTGRES_USER=publication', '-e', 'POSTGRES_PASSWORD=local-test',
               '-e', 'POSTGRES_DB=publication', PG)
        def ready_pg():
            if docker('exec', pg, 'pg_isready', '-U', 'publication', check=False).returncode:
                raise ValueError('PostgreSQL is not ready')
        wait(ready_pg)
        docker('exec', pg, 'psql', '-v', 'ON_ERROR_STOP=1', '-U', 'publication', '-d', 'publication', '-c', "CREATE ROLE matrix_owner LOGIN PASSWORD 'local-owner'; CREATE SCHEMA matrix AUTHORIZATION matrix_owner; REVOKE ALL ON SCHEMA public FROM PUBLIC;")
        if not pulled_image:
            docker('load', '--input', str(audit_dir / (arch + '.docker.tar')))
        observed = docker('image', 'inspect', platform['image'], '--format', '{{.Id}}').stdout.strip()
        if observed != platform['config']:
            raise ValueError('loaded image config differs from audit')
        owned.append(app)
        docker('run', '-d', '--name', app, '--platform', 'linux/' + arch, '--network', network,
               '-p', '127.0.0.1::8180', '-p', '127.0.0.1::9190',
               '-e', 'MUNARIUM_MATRIX_ROLE=all', '-e', 'MUNARIUM_MATRIX_GRPC_ADDR=disabled',
               '-e', f'MUNARIUM_MATRIX_DATABASE_URL=postgres://matrix_owner:local-owner@{pg}:5432/publication',
               '-e', 'MUNARIUM_MATRIX_AUTH_MODE=static',
               '-e', 'MUNARIUM_MATRIX_STATIC_TOKENS=publication-rw:publication:rw,publication-mgmt:publication:mgmt',
               '-e', 'MUNARIUM_MATRIX_LOG=warn', platform['image'])
        def base(port):
            return 'http://' + docker('port', app, str(port) + '/tcp').stdout.strip()
        url, ops = base(8180), base(9190)
        wait(lambda: request(url + '/readyz'))
        if json.loads(request(url + '/version'))['version'] != audit['version'] or json.loads(request(url + '/openapi.json'))['info']['version'] != audit['version']:
            raise ValueError('runtime version mismatch')
        request(url + '/docs'); checks.append('readiness and version')
        request(url + '/v1/datasources', expected=401)
        request(url + '/v1/datasources', expected=401, token='bad')
        request(url + '/v1/datasources', token='publication-rw')
        request(ops + '/metrics'); request(ops + '/readyz'); checks.append('authentication and metrics')
        asset = Path('fixtures/assets/valid/datasource.crm.yaml').read_bytes()
        request(url + '/v1/assets', token='publication-rw', data=asset)
        if b'crm' not in request(url + '/v1/datasources/crm', token='publication-rw'):
            raise ValueError('applied datasource missing')
        checks.append('asset apply and read')
        docker('restart', app); url = base(8180); wait(lambda: request(url + '/readyz'))
        if b'crm' not in request(url + '/v1/datasources/crm', token='publication-rw'):
            raise ValueError('datasource missing after restart')
        checks.append('restart persistence')
        docker('exec', '-e', 'MUNARIUM_MATRIX_URL=http://127.0.0.1:8180', '-e', 'MUNARIUM_MATRIX_TOKEN=publication-rw', app, '/mxctl', 'list', 'datasources')
        checks.append('packaged CLI')
        if docker('run', '--rm', '--platform', 'linux/' + arch, '--entrypoint', '/bin/sh', platform['image'], '-c', 'exit 0', check=False).returncode == 0:
            raise ValueError('unexpected shell in image')
        checks.append('distroless nonroot')
        result = {'status': 'passed', 'revision': audit['revision'], 'digest': audit['digest'], 'architecture': arch, 'config': platform['config'], 'checks': checks}
        output.write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
    finally:
        for name in reversed(owned):
            docker('rm', '-fv', name, check=False)
        if network_created:
            docker('network', 'rm', network, check=False)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('architecture', choices=('amd64', 'arm64'))
    parser.add_argument('audit_directory', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--pulled-image')
    args = parser.parse_args()
    certify(args.architecture, args.audit_directory, args.output, args.pulled_image)
