"""Minimal client of the official ZCode host socket for the native stands.

Pure wire functions first, socket effects at the end. It attaches to a running
official server; it never starts one and never replays a request.
"""
import base64
import http.client
import json
import os
import socket
import struct
from pathlib import Path

HEADER = 13  # type byte, id and ack (u32 each), payload length (u32)
REGULAR, REQUEST, READY, RESPONSE, FAILURES = 1, 100, 200, 201, (202, 203)
FRAME_LIMIT = 16 * 1024 * 1024


def encode_length(value):
    out = bytearray()
    while value >= 128:
        out.append(value & 127 | 128)
        value >>= 7
    return bytes(out) + bytes([value])


def decode_length(data, offset):
    value = 0
    for shift in range(0, 56, 7):
        if offset >= len(data):
            raise ValueError('truncated ZCode length')
        byte = data[offset]
        offset += 1
        value |= (byte & 127) << shift
        if byte < 128:
            return value, offset
    raise ValueError('invalid ZCode length')


def encode_value(value):
    if isinstance(value, str):
        raw = value.encode()
        return b'\x01' + encode_length(len(raw)) + raw
    if isinstance(value, list):
        return b'\x04' + encode_length(len(value)) + b''.join(map(encode_value, value))
    if type(value) is int and value >= 0:
        return b'\x06' + encode_length(value)
    raw = json.dumps(value).encode()
    return b'\x05' + encode_length(len(raw)) + raw


def decode_value(data, offset=0):
    if offset >= len(data):
        raise ValueError('truncated ZCode value')
    kind, offset = data[offset], offset + 1
    if kind == 0:
        return None, offset
    if kind not in (1, 2, 4, 5, 6):
        raise ValueError(f'unknown ZCode value type {kind}')
    size, offset = decode_length(data, offset)
    if kind == 6:
        return size, offset
    if kind == 4:
        items = []
        for _ in range(size):
            item, offset = decode_value(data, offset)
            items.append(item)
        return items, offset
    raw = data[offset:offset + size]
    if len(raw) != size:
        raise ValueError('truncated ZCode value')
    return (raw if kind == 2 else raw.decode() if kind == 1 else json.loads(raw)), offset + size


def encode_request(number, channel, method, args):
    body = encode_value([REQUEST, number, channel, method]) + encode_value(args)
    return struct.pack('>BIII', REGULAR, 0, 0, len(body)) + body


def decode_message(packet):
    """Return (header, payload), or None for keep-alives and acknowledgements."""
    if len(packet) < HEADER:
        raise ValueError('truncated ZCode message')
    if packet[0] != REGULAR:
        return None
    header, offset = decode_value(packet, HEADER)
    if not isinstance(header, list) or not header:
        raise ValueError('invalid ZCode message header')
    return header, decode_value(packet, offset)[0] if offset < len(packet) else None


def outcome(message, number):
    """Return (done, value) of request `number`; raise its native refusal."""
    if message is None or message[0][1:2] != [number]:
        return False, None
    kind = message[0][0]
    if kind in FAILURES:
        raise RuntimeError('ZCode refused the request: ' + json.dumps(message[1], default=str)[:800])
    return (True, message[1]) if kind == RESPONSE else (False, None)


def client_frame(payload, opcode=2, mask=None):
    mask = mask or os.urandom(4)
    size = len(payload)
    length = (bytes([128 | size]) if size < 126 else
              b'\xfe' + struct.pack('>H', size) if size < 65536 else b'\xff' + struct.pack('>Q', size))
    return bytes([128 | opcode]) + length + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload))


def ready_port(status):
    port = status.get('port')
    if (status.get('state') != 'ready' or status.get('host') != '127.0.0.1'
            or type(port) is not int or not 0 < port < 65536):
        raise ValueError('official ZCode server is not ready')
    return port


class HostClient:
    """One authenticated connection. Secrets stay in memory and out of errors."""

    def __init__(self, home, timeout=20):
        run = Path(home) / '.zcode/server/run'
        port = ready_port(json.loads((run / 'status.json').read_text()))
        token = (run / 'ingress-token').read_text().strip()
        self.number = 0
        self.socket = socket.create_connection(('127.0.0.1', port), timeout)
        self.stream = self.socket.makefile('rb')
        try:
            self._upgrade(port, token, self._capability(port, token, timeout))
            while (message := decode_message(self._packet())) is None or message[0][0] != READY:
                pass
        except BaseException:
            self.close()
            raise

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def close(self):
        self.stream.close()
        self.socket.close()

    @staticmethod
    def _capability(port, token, timeout):
        connection = http.client.HTTPConnection('127.0.0.1', port, timeout=timeout)
        try:
            connection.request('POST', '/api/rpc-host-capability', headers={'Authorization': 'Bearer ' + token})
            response = connection.getresponse()
            if response.status != 200:
                raise RuntimeError(f'ZCode host capability refused: HTTP {response.status}')
            return json.loads(response.read(65536))['capability']
        finally:
            connection.close()

    def _upgrade(self, port, token, capability):
        key = base64.b64encode(os.urandom(16)).decode()
        self.socket.sendall('\r\n'.join((
            'GET /ws/host HTTP/1.1', f'Host: 127.0.0.1:{port}', 'Upgrade: websocket', 'Connection: Upgrade',
            f'Sec-WebSocket-Key: {key}', 'Sec-WebSocket-Version: 13', f'Authorization: Bearer {token}',
            f'x-zcode-rpc-host-capability: {capability}', '', '')).encode())
        status = self.stream.readline(4096).split()
        if status[1:2] != [b'101']:
            raise RuntimeError('ZCode host socket refused the upgrade')
        while self.stream.readline(65536) not in (b'\r\n', b''):
            pass

    def _exact(self, size):
        data = self.stream.read(size)
        if len(data) != size:
            raise ConnectionError('ZCode host socket closed')
        return data

    def _packet(self):
        packet = b''
        while True:
            first, size = self._exact(2)
            if size > 125:
                size = int.from_bytes(self._exact(2 if size == 126 else 8), 'big')
            if len(packet) + size > FRAME_LIMIT:
                raise ValueError('ZCode message exceeds the bound')
            data, opcode = self._exact(size), first & 15
            if opcode == 8:
                raise ConnectionError('ZCode host socket closed')
            if opcode == 9:
                self.socket.sendall(client_frame(data, 10))
            elif opcode != 10:
                packet += data
                if first & 128:
                    return packet

    def call(self, channel, method, args):
        self.number += 1
        self.socket.sendall(client_frame(encode_request(self.number, channel, method, args)))
        while True:
            done, value = outcome(decode_message(self._packet()), self.number)
            if done:
                return value
