// The local service `--smoke` streams through the Rust proxy: `GET /stream?chunks=N`
// answers `chunk 0\n` … `chunk N-1\n`, one chunk every 30 ms, so the body must
// arrive in pieces. For the service UI checks (LUMINESCENT_SMOKE_UIS) it also serves
// the probe page the smoke embeds, on a plain-http host label as an instance's gateway
// serves its UIs (`http://ll-smoke-probe.localhost:<port>/probe`): the page's script
// asks `/probe-seen?mark`, and `GET /probe-seen` answers how many times it did, so the
// smoke tells a page that ran from a blank webview. Prints its port, then serves
// until killed.
//
//   bun scripts/smoke-echo.ts [port]   (default: any free port)

const PROBE_PAGE = `<!doctype html>
<title>smoke probe</title>
<body style="margin:0;background:#0a7;color:#fff;font:16px system-ui">
<p id="probe">smoke probe</p>
<script>fetch("/probe-seen?mark");</script>
</body>`;
let probesSeen = 0;

const server = Bun.serve({
  port: Number(process.argv[2] ?? 0),
  hostname: "127.0.0.1",
  fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/probe") {
      return new Response(PROBE_PAGE, { headers: { "content-type": "text/html" } });
    }
    if (url.pathname === "/probe-seen") {
      if (url.searchParams.has("mark")) probesSeen++;
      return new Response(String(probesSeen), { headers: { "content-type": "text/plain" } });
    }
    if (url.pathname !== "/stream") return new Response("not found", { status: 404 });
    const chunks = Number(url.searchParams.get("chunks") ?? 5);
    let i = 0;
    const encoder = new TextEncoder();
    const body = new ReadableStream<Uint8Array>({
      async pull(controller) {
        if (i >= chunks) return controller.close();
        await Bun.sleep(30);
        controller.enqueue(encoder.encode(`chunk ${i++}\n`));
      },
    });
    return new Response(body, { headers: { "content-type": "text/plain" } });
  },
});
console.log(server.port);
