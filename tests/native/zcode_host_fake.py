"""Loopback stand-in for the official ZCode host socket (capability + WebSocket)."""
import json
import socketserver
import struct
import threading

import zcode_host_client as wire


def server_frame(payload, first=0x82):
    size = len(payload)
    return bytes([first]) + (bytes([size]) if size < 126 else
        b'\x7e' + struct.pack('>H', size) if size < 65536 else b'\x7f' + struct.pack('>Q', size)) + payload


def packet(header, value):
    body = wire.encode_value(header) + wire.encode_value(value)
    return struct.pack('>BIII', 1, 0, 0, len(body)) + body


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        request = self.rfile.readline().split()
        headers = {}
        while (line := self.rfile.readline()) not in (b'\r\n', b''):
            name, value = line.decode().split(':', 1)
            headers[name.lower()] = value.strip()
        fake = self.server.fake
        if headers.get('authorization') != 'Bearer fixture-token':
            return self.wfile.write(b'HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n')
        if request[:2] == [b'POST', b'/api/rpc-host-capability']:
            body = b'{"capability":"fixture-capability"}'
            return self.wfile.write(b'HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n' % len(body) + body)
        if request[1] != b'/ws/host' or headers.get('x-zcode-rpc-host-capability') != 'fixture-capability':
            return self.wfile.write(b'HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n')
        self.wfile.write(b'HTTP/1.1 101 Switching Protocols\r\n\r\n' + server_frame(packet([200], None)))
        while data := self.rfile.read(2):
            size = data[1] & 127
            if size > 125:
                size = int.from_bytes(self.rfile.read(2 if size == 126 else 8), 'big')
            mask, raw = self.rfile.read(4), self.rfile.read(size)
            raw = bytes(b ^ mask[i % 4] for i, b in enumerate(raw))
            if data[0] & 15 == 10:
                fake.pongs.append(raw)
                continue
            header, args = wire.decode_message(raw)
            kind, value = fake.answer(header[2], header[3], args)
            reply = packet([kind, header[1]], value)
            # An event, a ping and a fragmented reply: what a real peer may interleave.
            self.wfile.write(server_frame(packet([204, 77], {'event': True})) + server_frame(b'beat', 0x89)
                             + server_frame(reply[:9], 0x02) + server_frame(reply[9:], 0x80))


class ZcodeHost:
    """Holds the project registry; `projects` maps nothing but saved roots."""

    def __init__(self, home, roots=(), padding=0):
        self.home, self.padding = home, padding
        self.projects = [self.project(root) for root in roots]
        self.calls, self.pongs = [], []

    @staticmethod
    def project(root):
        return {'id': 'project-' + root.strip('/').replace('/', '-'), 'roots': [{'rootPath': root}]}

    def answer(self, channel, method, args):
        self.calls.append((channel, method, args))
        if (channel, method) == ('project', 'readTree'):
            return 201, {'projects': self.projects, 'padding': 'x' * self.padding}
        if (channel, method) == ('project', 'saveProject'):
            self.projects.append(self.project(args[0]['primaryRoot']))
            return 201, self.projects[-1]
        return 202, {'message': 'unknown method ' + method}

    def __enter__(self):
        self.server = socketserver.ThreadingTCPServer(('127.0.0.1', 0), Handler)
        self.server.daemon_threads, self.server.fake = True, self
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        run = self.home / '.zcode/server/run'
        run.mkdir(parents=True)
        (run / 'ingress-token').write_text('fixture-token\n')
        (run / 'status.json').write_text(json.dumps(
            {'state': 'ready', 'host': '127.0.0.1', 'port': self.server.server_address[1]}))
        return self

    def __exit__(self, *_):
        self.server.shutdown()
        self.server.server_close()
