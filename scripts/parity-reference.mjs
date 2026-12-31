import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { parentPort, workerData } from 'node:worker_threads';

const { source, runDir, url, headers } = workerData;
const require = createRequire(resolve(source, 'package.json'));
globalThis.require = require;
const upstream = path => import(pathToFileURL(resolve(source, 'src', path)));
const request = new Request(url, { headers });
async function honoRequest() {
    const { default: app } = await upstream('Hono.js');
    const { Storage } = await import(pathToFileURL(require.resolve('@nsnanocat/util/polyfill/Storage.mjs')));
    Storage.dataFile = resolve(runDir, 'box.dat');
    return app.fetch(request);
}

let response;
try {
    response = await honoRequest();
} catch (error) {
    // The fetch utility may reject with a string on a dropped connection.
    if (typeof error !== 'string') throw error;
    response = new Response(null, { status: 500 });
}
const body = await response.arrayBuffer();
parentPort.postMessage({ status: response.status, headers: Object.fromEntries(response.headers), body }, [body]);
