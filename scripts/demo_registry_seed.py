# SPDX-License-Identifier: GPL-3.0-or-later
"""One-run TLS material and a scratch image for the isolated demo Engine."""
import base64
import gzip
import hashlib
import http.client
import io
import json
import os
import platform
import re
import secrets
import socket
import ssl
import subprocess
import tarfile
import tempfile
import time
from contextlib import closing
from pathlib import Path

HOST = 'registry.jewel.test'
REPOSITORY = HOST + '/acme/site'
_API = '/v2/' + REPOSITORY.removeprefix(HOST + '/')
_UPLOADS = _API + '/blobs/uploads/'
_MANIFEST = 'application/vnd.docker.distribution.manifest.v2+json'
_BINARY = 'application/octet-stream'


def prepare(root: Path, username: str, secret: str, htpasswd: bytes) -> None:
    """Create the four mount sources in a fresh, lease-owned directory on Linux."""
    line = htpasswd.rstrip(b'\r\n')
    name, _, hashed = line.partition(b':')
    if (not username or not secret or name != username.encode() or b'\n' in name or b'\r' in name
            or not re.fullmatch(rb'\$2[aby]\$\d\d\$[./A-Za-z0-9]{53}', hashed)):
        raise ValueError('Expected one bcrypt entry for the demo registry user')
    root.mkdir(mode=0o700, parents=True, exist_ok=True)

    def openssl(*args, data=b''):
        return subprocess.run(['openssl', *args], input=data, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL, check=True, timeout=20).stdout

    def private(path, data):
        with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'wb') as out:
            out.write(data)

    # Only the server key is mounted. Pipe the CA key directly to both signers.
    ca_key = openssl('genrsa', '2048')
    ca = root / 'ca.crt'
    with ca.open('xb') as out:
        out.write(openssl('req', '-x509', '-new', '-key', '/dev/stdin', '-days', '1', '-sha256',
                          '-subj', '/CN=Jewel Demo CA', '-addext', 'basicConstraints=critical,CA:TRUE,pathlen:0',
                          '-addext', 'keyUsage=critical,keyCertSign,cRLSign', data=ca_key))
    key = root / 'server.key'
    private(key, openssl('genrsa', '2048'))
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        csr, ext = Path(tmp) / 'server.csr', Path(tmp) / 'extensions'
        openssl('req', '-new', '-key', key, '-subj', '/CN=' + HOST, '-out', csr)
        ext.write_text(f'subjectAltName=DNS:{HOST}\nbasicConstraints=critical,CA:FALSE\n'
                       'keyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n')
        with (root / 'server.crt').open('xb') as out:
            out.write(openssl('x509', '-req', '-in', csr, '-CA', ca, '-CAkey', '/dev/stdin',
                              '-set_serial', '0x' + secrets.token_hex(16), '-days', '1', '-sha256',
                              '-extfile', ext, data=ca_key))
    private(root / 'htpasswd', line + b'\n')


def _digest(data):
    return 'sha256:' + hashlib.sha256(data).hexdigest()


def _image(runtime=None):
    arch = {'x86_64': 'amd64', 'aarch64': 'arm64'}[platform.machine()]
    marker = secrets.token_hex(32).encode() + b'\n'
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode='w', format=tarfile.USTAR_FORMAT) as archive:
        entry = tarfile.TarInfo('jewel-demo.txt')
        entry.size = len(marker)
        archive.addfile(entry, io.BytesIO(marker))
        if runtime:
            # A one-run layer with executable tools from the pinned inner daemon.
            for name, encoded in runtime.items():
                if not re.fullmatch(r'bin/busybox|lib/ld-musl-(?:x86_64|aarch64)\.so\.1', name):
                    raise ValueError('Unexpected fixture file')
                data = base64.b64decode(encoded, validate=True)
                if not data.startswith(b'\x7fELF') or len(data) > 4 * 1024 * 1024:
                    raise ValueError('Invalid fixture executable')
                entry = tarfile.TarInfo(name)
                entry.size, entry.mode = len(data), 0o755
                archive.addfile(entry, io.BytesIO(data))
    raw = buf.getvalue()
    layer = gzip.compress(raw, mtime=0)
    config = json.dumps({
        'architecture': arch, 'os': 'linux', 'config': {},
        'rootfs': {'type': 'layers', 'diff_ids': [_digest(raw)]},
        'history': [{'created_by': 'Jewel demo'}],
    }).encode()

    def descriptor(media, data):
        return {'mediaType': media, 'size': len(data), 'digest': _digest(data)}

    manifest = json.dumps({
        'schemaVersion': 2, 'mediaType': _MANIFEST,
        'config': descriptor('application/vnd.docker.container.image.v1+json', config),
        'layers': [descriptor('application/vnd.docker.image.rootfs.diff.tar.gzip', layer)],
    }).encode()
    return layer, config, manifest


class _Loopback(http.client.HTTPSConnection):
    def connect(self):
        # Bypass DNS and proxies without changing the Host header, SNI or TLS identity.
        with socket.create_connection(('127.0.0.1', 443), self.timeout) as tcp:
            self.sock = self._context.wrap_socket(tcp, server_hostname=HOST)


def _upload_path(location, digest):
    # Distribution issues absolute or origin-relative URLs with signed upload state.
    match = re.fullmatch(rf'(?:https://{re.escape(HOST)}(?::443)?)?'
                         rf'({re.escape(_UPLOADS)}[a-zA-Z0-9-]+(?:\?[^\s#]+)?)', location)
    if not match:
        raise RuntimeError('Invalid demo registry upload location')
    path = match[1]
    return path + ('&' if '?' in path else '?') + 'digest=' + digest


def seed(root: Path, username: str, secret: str, runtime=None) -> tuple[str, str]:
    """Run in the Engine network namespace, with only ca.crt mounted read-only."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations(cafile=str(root / 'ca.crt'))
    context.hostname_checks_common_name = False
    def basic(password):
        return 'Basic ' + base64.b64encode(f'{username}:{password}'.encode()).decode('ascii')

    def request(method, path, status, *, body=None, media=_BINARY, expected=None, timeout=5, password=secret):
        headers = {'Accept': media}
        if password is not None:
            headers['Authorization'] = basic(password)
        if body is not None:
            headers['Content-Type'] = media
        # http.client never follows redirects. Don't surface server text or upload state.
        with closing(_Loopback(HOST, context=context, timeout=timeout)) as conn:
            conn.request(method, path, body, headers)
            with conn.getresponse() as response:
                if response.status != status:
                    raise RuntimeError(f'Demo registry {method}: expected {status}, got {response.status}')
                if expected is not None and (response.getheader('Docker-Content-Digest') != _digest(expected)
                                             or response.read(len(expected) + 1) != expected):
                    raise RuntimeError('Demo registry digest readback failed')
                return response.getheader('Location', '')

    deadline = time.monotonic() + 15
    while (remaining := deadline - time.monotonic()) > 0:
        try:
            request('GET', '/v2/', 401, timeout=min(1, remaining), password=None)
            break
        except (ConnectionError, TimeoutError, ssl.SSLEOFError):
            time.sleep(max(0, min(.2, deadline - time.monotonic())))
    else:
        raise TimeoutError('Demo registry not ready within 15 seconds')

    layer, config, manifest = _image(runtime)
    for blob in (layer, config):
        location = request('POST', _UPLOADS, 202, body=b'')
        request('PUT', _upload_path(location, _digest(blob)), 201, body=blob)
    digest = _digest(manifest)
    path = _API + '/manifests/' + digest
    request('PUT', path, 201, body=manifest, media=_MANIFEST)
    request('GET', path, 401, media=_MANIFEST, password='wrong-' + secret)
    request('GET', path, 200, media=_MANIFEST, expected=manifest)
    for blob in (config, layer):
        request('GET', _API + '/blobs/' + _digest(blob), 200, expected=blob)
    return digest, _digest(config)
