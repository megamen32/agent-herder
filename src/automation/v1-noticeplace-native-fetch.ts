import { request as httpRequest } from 'node:http';
import { request as httpsRequest } from 'node:https';
import { Readable } from 'node:stream';

/** Node fetch drops a custom Host. Native loopback ingress requires the public authority. */
export const noticePlaceNativeFetch: typeof fetch = async (input, init) => {
  const request = new Request(input, init);
  const url = new URL(request.url);
  if (!['http:', 'https:'].includes(url.protocol)) throw new Error('noticeplace_native_protocol_invalid');
  const headers = new Headers(request.headers);
  // Preserve the explicitly pinned ingress authority as an actual HTTP header.
  new Headers(init?.headers).forEach((value, key) => headers.set(key, value));
  const body = request.body ? Buffer.from(await request.arrayBuffer()) : undefined;
  return new Promise<Response>((resolve, reject) => {
    const send = url.protocol === 'https:' ? httpsRequest : httpRequest;
    const outgoing = send(url, {
      method: request.method, headers: Object.fromEntries(headers), signal: request.signal,
    }, incoming => {
      const status = incoming.statusCode ?? 502;
      // The scoped native token must never follow a redirect, including same-origin redirects.
      if (status >= 300 && status < 400) {
        incoming.resume();
        reject(new Error('noticeplace_native_redirect_refused'));
        return;
      }
      const responseHeaders = new Headers();
      for (const [key, values] of Object.entries(incoming.headers)) {
        for (const value of Array.isArray(values) ? values : values === undefined ? [] : [values]) {
          responseHeaders.append(key, value);
        }
      }
      const empty = request.method === 'HEAD' || status === 204 || status === 205;
      if (empty) incoming.resume();
      resolve(new Response(empty ? null : Readable.toWeb(incoming) as ReadableStream<Uint8Array>, {
        status, headers: responseHeaders,
      }));
    });
    outgoing.once('error', reject);
    outgoing.end(body);
  });
};
