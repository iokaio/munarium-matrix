# SPDX-License-Identifier: Apache-2.0
"""Read the public registry tag list without a registry credential."""
import os
import tempfile
from pathlib import Path
from publish import registry_client, tags


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='matrix-registry-read-') as directory:
        os.environ['DOCKER_CONFIG'] = directory
        os.environ['REGCTL_CONFIG'] = str(Path(directory) / 'regctl.json')
        client = Path(directory) / 'regctl'
        registry_client(client)
        current = tags(client)
        print(f'Public image registry query succeeded ({len(current)} tags).')
