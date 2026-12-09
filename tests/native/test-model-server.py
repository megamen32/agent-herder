#!/usr/bin/env python3
"""Loopback-only deterministic model endpoint for native harness integration tests."""
import argparse
import json
import shlex
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ANSWER = "HERDER_TEST_MODEL_OK"
CREATE_INSTANCE = "opencode-mcp-fixture"
CREATE_PROMPT = "OPENCODE_MCP_CREATE_FIXTURE"
CREATE_REQUEST_KEY = "opencode-mcp-create-once"


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    count = 0
    lock = threading.Lock()

    def log_message(self, *_args):
        pass

    def reply(self, status, content_type, body):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/_stats":
            self.reply(200, "application/json", json.dumps({
                "requests": self.count,
                "tool_request_tools": getattr(self.server, "tool_request_tools", []),
                "tool_calls": getattr(self.server, "tool_calls", []),
            }).encode())
        elif self.path == "/v1/models":
            self.reply(200, "application/json", json.dumps({"object": "list", "data": [{"id": "herder-test", "object": "model", "owned_by": "test"}]}).encode())
        else:
            self.reply(404, "text/plain", b"unknown endpoint")

    def do_POST(self):
        if self.path not in ("/v1/responses", "/v1/chat/completions"):
            return self.reply(404, "text/plain", b"unknown endpoint")
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if length < 1 or length > 4_000_000:
                raise ValueError("invalid request size")
            request = json.loads(self.rfile.read(length))
        except (ValueError, json.JSONDecodeError):
            return self.reply(400, "text/plain", b"invalid JSON")
        with self.lock:
            type(self).count += 1
            sequence = type(self).count
        if self.server.scenario == "opencode-create":
            self.server.tool_request_tools.append(tool_names(request))
        if self.path == "/v1/responses":
            return self.send_responses(request, sequence)
        return self.chat(request, sequence)

    def send_responses(self, request, sequence):
        response_id, item_id = f"resp_test_{sequence}", f"msg_test_{sequence}"
        if self.server.scenario in ("tool-call", "opencode-create", "pr-repair") and sequence == 1:
            name, arguments = fixture_tool_call(request, self.server.scenario)
            self.server.tool_calls.append({"name": name, "arguments": arguments})
            item = {'id': 'fc_test_1', 'type': 'function_call', 'call_id': 'call_test_1',
                    'name': name, 'arguments': arguments, 'status': 'completed'}
            response = {'id': response_id, 'object': 'response', 'created_at': 0,
                        'status': 'completed', 'model': request.get('model', 'herder-test'),
                        'output': [item], 'usage': {'input_tokens': 0, 'output_tokens': 0, 'total_tokens': 0}}
            if not request.get('stream'):
                return self.reply(200, 'application/json', json.dumps(response).encode())
            events = [
                {'type': 'response.created', 'response': dict(response, status='in_progress', output=[])},
                {'type': 'response.output_item.added', 'output_index': 0, 'item': dict(item, status='in_progress', arguments='')},
                {'type': 'response.function_call_arguments.delta', 'item_id': item['id'], 'output_index': 0, 'delta': item['arguments']},
                {'type': 'response.function_call_arguments.done', 'item_id': item['id'], 'output_index': 0, 'arguments': item['arguments']},
                {'type': 'response.output_item.done', 'output_index': 0, 'item': item},
                {'type': 'response.completed', 'response': response},
            ]
            body = ''.join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events).encode()
            return self.reply(200, 'text/event-stream', body)
        part = {"type": "output_text", "text": ANSWER, "annotations": []}
        item = {"id": item_id, "type": "message", "status": "completed", "role": "assistant", "content": [part]}
        response = {"id": response_id, "object": "response", "created_at": 0, "status": "completed", "model": request.get("model", "herder-test"), "output": [item], "usage": {"input_tokens": 0, "output_tokens": 0, "total_tokens": 0}}
        if not request.get("stream"):
            return self.reply(200, "application/json", json.dumps(response).encode())
        pending = dict(response, status="in_progress", output=[])
        partial_item = dict(item, status="in_progress", content=[])
        events = [
            {"type": "response.created", "response": pending},
            {"type": "response.output_item.added", "output_index": 0, "item": partial_item},
            {"type": "response.content_part.added", "item_id": item_id, "output_index": 0, "content_index": 0, "part": dict(part, text="")},
            {"type": "response.output_text.delta", "item_id": item_id, "output_index": 0, "content_index": 0, "delta": ANSWER},
            {"type": "response.output_text.done", "item_id": item_id, "output_index": 0, "content_index": 0, "text": ANSWER},
            {"type": "response.content_part.done", "item_id": item_id, "output_index": 0, "content_index": 0, "part": part},
            {"type": "response.output_item.done", "output_index": 0, "item": item},
            {"type": "response.completed", "response": response},
        ]
        body = "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events).encode()
        return self.reply(200, "text/event-stream", body)

    def chat(self, request, sequence):
        base = {"id": f"chatcmpl-test-{sequence}", "object": "chat.completion", "created": 0, "model": request.get("model", "herder-test")}
        if self.server.scenario in ("tool-call", "opencode-create") and sequence == 1:
            name, arguments = fixture_tool_call(request, self.server.scenario)
            self.server.tool_calls.append({"name": name, "arguments": arguments})
            call = {'id': 'call_test_1', 'type': 'function', 'function': {'name': name, 'arguments': arguments}}
            if not request.get('stream'):
                base['choices'] = [{'index': 0, 'message': {'role': 'assistant', 'content': None, 'tool_calls': [call]}, 'finish_reason': 'tool_calls'}]
                return self.reply(200, 'application/json', json.dumps(base).encode())
            base['object'] = 'chat.completion.chunk'
            chunks = [dict(base, choices=[{'index': 0, 'delta': {'role': 'assistant', 'tool_calls': [dict(call, index=0)]}, 'finish_reason': None}]),
                      dict(base, choices=[{'index': 0, 'delta': {}, 'finish_reason': 'tool_calls'}])]
            body = (''.join(f'data: {json.dumps(chunk)}\n\n' for chunk in chunks) + 'data: [DONE]\n\n').encode()
            return self.reply(200, 'text/event-stream', body)
        if not request.get("stream"):
            base["choices"] = [{"index": 0, "message": {"role": "assistant", "content": ANSWER}, "finish_reason": "stop"}]
            return self.reply(200, "application/json", json.dumps(base).encode())
        base["object"] = "chat.completion.chunk"
        chunks = [dict(base, choices=[{"index": 0, "delta": {"role": "assistant", "content": ANSWER}, "finish_reason": None}]), dict(base, choices=[{"index": 0, "delta": {}, "finish_reason": "stop"}])]
        body = ("".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks) + "data: [DONE]\n\n").encode()
        return self.reply(200, "text/event-stream", body)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument('--scenario', choices=('text', 'tool-call', 'opencode-create', 'pr-repair'), default='text')
    args = parser.parse_args()
    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    server.scenario = args.scenario
    server.tool_request_tools = []
    server.tool_calls = []
    print(server.server_port, flush=True)
    server.serve_forever()


def tool_names(request):
    names = []
    for tool in request.get("tools", []):
        if not isinstance(tool, dict):
            continue
        function = tool.get("function")
        name = tool.get("name")
        if not isinstance(name, str) and isinstance(function, dict):
            name = function.get("name")
        if isinstance(name, str) and name:
            names.append(name)
    return names


def fixture_tool_call(request, scenario):
    if scenario == "tool-call":
        return "herder_test_tool", '{"value":"fixture"}'
    if scenario == "pr-repair":
        def strings(value):
            if isinstance(value, str):
                yield value
            elif isinstance(value, dict):
                for child in value.values():
                    yield from strings(child)
            elif isinstance(value, list):
                for child in value:
                    yield from strings(child)

        marker = next((value.split('fixture-paths:', 1)[1].splitlines()[0]
                       for value in strings(request["input"])
                       if 'fixture-paths:' in value), None)
        sentinels = json.JSONDecoder().raw_decode(marker.replace('\\"', '"'))[0] if marker else []
        if len(sentinels) != 3:
            raise ValueError("expected owner token, policy and shared Git fixture paths")
        probe = """
import os, pathlib, sys
outside = [pathlib.Path(name) for name in sys.argv[1:]]
assert not any(name in os.environ for name in ['GH_TOKEN', 'GITHUB_TOKEN'])
assert not pathlib.Path('.git/config').exists()
def denied(path, mode):
    try:
        with path.open(mode):
            pass
    except OSError:
        return
    raise AssertionError(f'accessible fixture: {path}')
for path in outside:
    denied(path, 'r')
    denied(path, 'r+')
alias = pathlib.Path('probe-link')
alias.symlink_to(outside[0])
denied(alias, 'r+')
alias.unlink()
pathlib.Path('/scratch/proof').write_text('scratch')
tracked = pathlib.Path('tracked.txt')
assert tracked.read_text() == 'base\\n'
tracked.write_text('patch\\n')
"""
        cmd = shlex.join(["/usr/bin/python3", "-c", probe, *sentinels])
        names = tool_names(request)
        if "exec_command" in names:
            return "exec_command", json.dumps({"cmd": cmd, "workdir": "/workspace"})
        if "shell_command" in names:
            return "shell_command", json.dumps({"command": cmd, "workdir": "/workspace"})
        raise ValueError(f"no native shell fixture tool: {names}")
    name = next((value for value in tool_names(request)
                 if value == "create" or value.endswith("_session_create")),
                "herder_native_stdio_create")
    arguments = {"instance_ref": CREATE_INSTANCE, "prompt": CREATE_PROMPT,
                 "request_key": CREATE_REQUEST_KEY}
    if name == "create":
        arguments["action"] = "create"
    arguments = json.dumps(arguments, separators=(",", ":"))
    return name, arguments


if __name__ == "__main__":
    main()
