// Loaded in workerd alongside Wrangler's bundle. Each Rust process has a matching store.
import app, { Storage, database_default as database } from './Hono.js';

// A thrown Miniflare outboundService error becomes an HTTP 500 with a Node
// stack. Reject at the fetch boundary to exercise the Worker's network error path.
const fetchNative = globalThis.fetch.bind(globalThis);
globalThis.fetch = (url, options) => {
    if (url === 'https://weatherkit.apple.com/fixture-broken') {
        return Promise.reject(new Error('Network connection lost.'));
    }
    return fetchNative(url, options);
};

const stores = new Map();
const defaults = structuredClone(database);
const RealDate = Date;
let clock;
globalThis.Date = class extends RealDate {
    constructor(...args) {
        if (args.length) super(...args);
        else super(clock);
    }
    static now() { return clock; }
};

export default {
    fetch(request, env, context) {
        const headers = new Headers(request.headers);
        const sample = JSON.parse(decodeURIComponent(headers.get('x-fixture-settings')));
        headers.delete('x-fixture-settings');
        clock = sample.clock;
        Object.assign(database, structuredClone(defaults));
        if (!stores.has(sample.instance)) {
            // The harness retains the default instance and eight configured servers.
            if (stores.size >= 9) {
                const expired = [...stores.keys()].find(id => id !== 0);
                stores.delete(expired);
            }
            stores.set(sample.instance, { iRingo: { WeatherKit: { Settings: sample.settings } } });
        }
        Storage.data = stores.get(sample.instance);
        return app.fetch(new Request(request, { headers }), env, context);
    },
};
