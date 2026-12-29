import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { parentPort, workerData } from 'node:worker_threads';

const { source, runDir, url, headers, entry } = workerData;
const require = createRequire(resolve(source, 'package.json'));
globalThis.require = require;
const upstream = path => import(pathToFileURL(resolve(source, 'src', path)));
const request = new Request(url, { headers });
globalThis.$request = { url: request.url, method: request.method, headers };

// Client scripts receive $argument before @nsnanocat/util runs its one-time parser.
// Let the locked dependency do that parsing, including its handling of empty values.
async function moduleRequest() {
    const { default: adapter } = await upstream('class/HonoWorkerAdapter.mjs');
    const { Hono } = require('hono/tiny');
    const app = new Hono().all('/:rest{.*}', async c => {
        const input = adapter.buildArgument(await adapter.buildRequest(c.req));
        const { Request: processRequest } = await upstream('process/Request.mjs');
        const { Response: processResponse } = await upstream('process/Response.mjs');
        const { fetch, Storage } = await import(pathToFileURL(resolve(source, 'node_modules/@nsnanocat/util/index.node.mjs')));
        Storage.dataFile = resolve(runDir, 'box.dat');
        const { $request, $response } = await processRequest(input);
        const output = $response ?? await processResponse($request, await fetch($request));
        return adapter.writeResponse(c, output);
    });
    return app.fetch(request);
}

async function honoRequest() {
    const { default: app } = await upstream('Hono.js');
    const { Storage } = await import(pathToFileURL(require.resolve('@nsnanocat/util/polyfill/Storage.mjs')));
    Storage.dataFile = resolve(runDir, 'box.dat');
    return app.fetch(request);
}

let response;
try {
    response = await (entry === 'module' ? moduleRequest() : honoRequest());
} catch (error) {
    // The fetch utility may reject with a string on a dropped connection.
    if (typeof error !== 'string') throw error;
    response = new Response(null, { status: 500 });
}
const body = await response.arrayBuffer();
parentPort.postMessage({ status: response.status, headers: Object.fromEntries(response.headers), body }, [body]);
