import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer, request } from 'node:http';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { Worker } from 'node:worker_threads';
import { brotliCompressSync, deflateSync, gzipSync, zstdCompressSync } from 'node:zlib';

const root = fileURLToPath(new URL('..', import.meta.url));
if (![3, 5].includes(process.argv.length)) {
    console.error('Usage: node scripts/verify-parity.mjs /path/to/official-NSRingo-WeatherKit-checkout [bundle/Hono.js /path/to/miniflare]');
    process.exit(2);
}
// Mirror workerd in the reference. Rust runs under Asia/Shanghai to catch host-timezone leaks.
process.env.TZ = 'UTC';
const source = resolve(process.argv[2]);
const require = createRequire(resolve(source, 'package.json'));
const { Builder, ByteBuffer } = require('flatbuffers');
const { WK2, WK3 } = await import(pathToFileURL(require.resolve('@nsringo/weatherkit')));
const { default: database } = await import(pathToFileURL(resolve(source, 'src/function/database.mjs')));
const binaryFixtures = await Promise.all([2, 3].map(version =>
    readFile(resolve(root, `tests/fixtures/wk${version}-weather.synthetic.bin`))));
const runDir = await mkdtemp(resolve(tmpdir(), 'weatherkit-parity-'));
const upstreamAssets = 'https://raw.githubusercontent.com/NSRingo/WeatherKit/main/images/icon/';
const hostPadding = upstreamAssets.length - 'http://weatherkit..test/assets/providers/'.length;
const origin = 'http://weatherkit.' + 'x'.repeat(hostPadding) + '.test';
const clock = Date.parse('2026-12-24T18:30:00.321Z');
const clients = ['lpx', 'sgmodule', 'srmodule', 'stoverride', 'yaml'];
const id = "jian'an-101180407";
const alertPath = `/severe-weather/${id}.html`;
const alertOrigin = `https://www.qweather.com${alertPath}?from=AppleWeatherService`;
const appleAlertPage = '<!doctype html><title>Apple 预警夹具</title><main id="alert-details"></main>';
const appleWeather = '/api/v3/weather/zh-Hans-CN/32.125/119.5';
const weatherParameters = 'country=CN&Weather.Provider=QWeather&Weather.Replace=CN&NextHour.Provider=QWeather&API.QWeather.Token=fixture-only';
const forecastStart = Date.parse('2026-07-16T00:00:00Z') / 1000;
const dailyDate = '2026-07-16T00:00:00Z';
const dailyStart = Date.parse(dailyDate) / 1000;
const qweatherNow = {
    cloud: '50', dew: '24', feelsLike: '28', humidity: '80', precip: '1.0',
    pressure: '1000', pubTime: '2026-07-16T08:00:00+08:00', temp: '26',
    text: '中雨', vis: '10', wind360: '180', windSpeed: '3',
};
const qweatherFixtures = {
    '/v7/weather/now': { now: qweatherNow },
    '/v7/weather/168h': { hourly: [{ ...qweatherNow, fxTime: '2026-07-16T09:00:00+08:00', pop: '80' }] },
    '/v7/weather/10d': { daily: [{
        fxDate: '2026-07-16', moonPhase: '满月', moonrise: '20:00', moonset: '06:00',
        sunrise: '05:48', sunset: '19:10', tempMax: '30', tempMin: '25',
        textDay: '中雨', textNight: '阴', uvIndex: '5', wind360Day: '180',
        wind360Night: '200', windSpeedDay: '3', windSpeedNight: '2',
    }] },
    '/v7/minutely/5m': {
        minutely: [{ fxTime: '2026-07-16T08:05:00+08:00', precip: '0.2' }],
        summary: '未来一小时有小雨',
    },
};
const qweatherAlerts = {
    metadata: { attributions: ['国家预警信息发布中心', '当前预警数据可能存在延迟或信息过时'] },
    alerts: [{
        id: 'fixture-alert', areaId: '320100', areaName: '测试市', senderName: '测试市气象台',
        issuedTime: '2026-12-24T02:10Z', effectiveTime: '2026-12-24T02:10Z',
        onsetTime: '2026-12-24T02:15Z', expiresTime: '2026-12-24T10:10Z',
        eventType: { name: '高温', code: '1009' }, severity: 'severe',
        headline: '测试市气象台发布高温橙色预警信号。', description: '请注意防暑降温。',
        responseTypes: ['monitor'], instruction: '1. 注意防暑降温。\n2. 避免户外活动。',
    }],
};
const qweatherAir = {
    metadata: { tag: 'air-fixture' },
    indexes: [{ code: 'cn-mee', aqi: 45.5, level: null }],
    pollutants: [
        { code: 'pm2p5', concentration: { value: 31, unit: 'μg/m3' }, subIndexes: [{ code: 'cn-mee', aqi: 45.5 }] },
        { code: 'o3', concentration: { value: 0.05, unit: 'ppm' } },
        { code: 'co', concentration: { value: 0.7, unit: 'mg/m3' } },
    ],
};
const appleSourceMetadata = { providerName: 'Apple', appleField: 'retained' };
const appleWarnings = {
    metadata: { language: 'zh-CN', providerName: 'National Early Warning Center' },
    detailsUrl: alertOrigin,
    alerts: [{ description: '旧摘要', source: 'unknown', expireTime: 1798164000, severity: 'UNKNOWN' }],
};
// Seed previous Apple values so a skipped assignment cannot masquerade as a cleared field.
const appleDay = {
    temperatureMax: 24, precipitationChance: 90, moonPhase: 'FULL',
    daytimeForecast: { precipitationChance: 91 }, overnightForecast: { precipitationChance: 92 },
};
const appleHour = {
    forecastStart: forecastStart + 3600, temperature: 21, precipitationChance: 90,
    precipitationAmount: { expected: 10, minimum: 8, maximum: 12 },
};
// Build sparse tables directly so the NaN fixture can bypass SDK input validation.
function wk2RainFixture(temperature = 21) {
    const b = new Builder(1024);
    const provider = b.createString('Apple');
    WK2.Metadata.startMetadata(b);
    WK2.Metadata.addProviderName(b, provider);
    const metadata = WK2.Metadata.endMetadata(b);
    const part = chance => {
        WK2.DayPartForecast.startDayPartForecast(b);
        WK2.DayPartForecast.addPrecipitationChance(b, chance);
        return WK2.DayPartForecast.endDayPartForecast(b);
    };
    const daytime = part(91), overnight = part(92);
    const days = [dailyStart, dailyStart + 86400].map(time => {
        WK2.DayWeatherConditions.startDayWeatherConditions(b);
        WK2.DayWeatherConditions.addForecastStart(b, time);
        WK2.DayWeatherConditions.addTemperatureMax(b, 24);
        WK2.DayWeatherConditions.addMoonPhase(b, WK2.MoonPhase.FULL);
        WK2.DayWeatherConditions.addPrecipitationChance(b, 90);
        WK2.DayWeatherConditions.addDaytimeForecast(b, daytime);
        WK2.DayWeatherConditions.addOvernightForecast(b, overnight);
        return WK2.DayWeatherConditions.endDayWeatherConditions(b);
    });
    const hours = [forecastStart + 3600, forecastStart + 7200].map(time => {
        WK2.HourWeatherConditions.startHourWeatherConditions(b);
        WK2.HourWeatherConditions.addForecastStart(b, time);
        WK2.HourWeatherConditions.addTemperature(b, temperature);
        WK2.HourWeatherConditions.addSnowfallIntensity(b, 1.25);
        WK2.HourWeatherConditions.addSnowfallAmount(b, 3.5);
        WK2.HourWeatherConditions.addPrecipitationChance(b, 90);
        WK2.HourWeatherConditions.addPrecipitationAmount(b, 10);
        return WK2.HourWeatherConditions.endHourWeatherConditions(b);
    });
    const daily = WK2.DailyForecastData.createDailyForecastData(b, metadata, WK2.DailyForecastData.createDaysVector(b, days));
    const hourly = WK2.HourlyForecastData.createHourlyForecastData(b, metadata, WK2.HourlyForecastData.createHoursVector(b, hours));
    WK2.Weather.startWeather(b);
    WK2.Weather.addForecastDaily(b, daily);
    WK2.Weather.addForecastHourly(b, hourly);
    b.finish(WK2.Weather.endWeather(b));
    return b.asUint8Array();
}
function encodeWeather(sdk, data) {
    const builder = new Builder(1024);
    builder.finish(sdk.Codec.encode('Weather', builder, data));
    return builder.asUint8Array();
}

const wk2Products = encodeWeather(WK2, {
    airQuality: { metadata: appleSourceMetadata, pollutants: [], previousDayComparison: 'SAME', scale: 'EPA_NowCast.1' },
    locationInfo: { primaryName: '测试市', secondaryName: '测试区' },
    news: { placements: [{ articles: [{ cta: { label: '详情', url: 'https://example.test/news' } }] }] },
    weatherAlerts: {
        ...appleWarnings,
        metadata: { language: 'zh-CN', providerName: 'QWeather' },
        alerts: [{ ...appleWarnings.alerts[0], area: '测试区', eventTexts: [
            { language: 'zh-CN', message: '暴雨' }, { language: 'en', message: 'Rain' },
        ] }],
    },
});
// Old WK2 summaries stored adjacent bytes where the new schema expects two offsets.
const legacy = new Builder(256);
legacy.startObject(24);
legacy.addFieldInt8(22, 1, 0);
legacy.addFieldInt8(23, 2, 0);
const summaries = WK2.WeatherAlertCollectionData.createAlertsVector(legacy, [legacy.endObject()]);
const collection = WK2.WeatherAlertCollectionData.createWeatherAlertCollectionData(legacy, 0, 0, summaries);
WK2.Weather.startWeather(legacy);
WK2.Weather.addWeatherAlerts(legacy, collection);
legacy.finish(WK2.Weather.endWeather(legacy));
const flatFixtures = new Map([
    ['wk2-precipitation', wk2RainFixture()], ['wk2-nan', wk2RainFixture(NaN)],
    ['wk2-products', wk2Products], ['wk2-legacy', legacy.asUint8Array()],
]);
const sdkFixture = encodeWeather(WK3, {
    currentWeather: { temperature: 20, temperatureDewPoint: 12, metadata: appleSourceMetadata },
    forecastDaily: { metadata: appleSourceMetadata, days: [
        { ...appleDay, forecastStart: dailyStart }, { forecastStart: dailyStart + 86400, temperatureMax: 25 },
    ] },
    forecastHourly: { metadata: appleSourceMetadata, hours: [
        appleHour,
        { forecastStart: forecastStart + 7200, temperature: 22 },
    ] },
    airQuality: { metadata: appleSourceMetadata, pollutants: [], previousDayComparison: 'SAME', scale: 'EPA_NowCast.1' },
    weatherAlerts: appleWarnings,
    weatherEvents: {
        metadata: appleSourceMetadata, locale: 'zh-Hans-CN',
        events: [{
            eventType: 'PRECIPITATION', startTime: forecastStart, summaryText: '合成降水事件',
            precipitationDetails: { precipitationType: ['RAIN'], organization: ['SCATTERED'] },
        }],
    },
});
const waqiStation = {
    aqi: '104.9', idx: 123, dominentpol: 'pm25', time: { v: forecastStart },
    city: { name: '测试站', geo: [32.13, 119.5], url: 'https://waqi.info/fixture/' },
};
const caiyunAir = {
    status: 'ok', server_time: forecastStart, location: [32.125, 119.5],
    result: { server_time: forecastStart - 42, realtime: {
        status: 'ok', cloudrate: 0.25, skycon: 'CLEAR_DAY', humidity: 0.65, pressure: 101300,
        precipitation: { local: { intensity: 0 } }, temperature: 27, apparent_temperature: 28,
        visibility: 10, wind: { direction: 90, speed: 3 }, air_quality: {
            obs_time: '2026-07-16T08:00:00+08:00', description: { usa: 'Moderate', chn: '良' },
            aqi: { usa: 87, chn: 60 }, pm25: 30, pm10: 40, o3: 50, no2: 20, so2: 5, co: 0.5,
        },
    } },
};
const caiyunForecast = {
    daily: {
        status: 'ok', skycon: [{ date: dailyDate, value: 'MODERATE_RAIN' }],
        skycon_08h_20h: [{ value: 'MODERATE_RAIN' }], skycon_20h_32h: [{ value: 'CLOUDY' }],
        humidity: [{ max: 0.9, min: 0.4 }], cloudrate: [{ avg: 0.6 }],
        temperature: [{ max: 30, min: 25 }], temperature_08h_20h: [{ max: 30, min: 28 }],
        temperature_20h_32h: [{ max: 28, min: 25 }], visibility: [{ max: 10, min: 5 }],
        precipitation: [{ probability: 72.5 }], precipitation_08h_20h: [{ probability: 80.5 }],
        precipitation_20h_32h: [{ probability: 40.5 }],
        wind: [{ avg: { speed: 3 }, max: { speed: 5 } }],
        wind_08h_20h: [{ avg: { speed: 3, direction: 180 }, max: { speed: 5 } }],
        wind_20h_32h: [{ avg: { speed: 2, direction: 200 }, max: { speed: 4 } }],
    },
    hourly: {
        status: 'ok', skycon: [{ datetime: '2026-07-16T09:00:00+08:00', value: 'MODERATE_RAIN' }],
        cloudrate: [{ value: 0.5 }], humidity: [{ value: 0.8 }], pressure: [{ value: 100000 }],
        temperature: [{ value: 26 }], apparent_temperature: [{ value: 27 }], visibility: [{ value: 10 }],
        wind: [{ direction: 180, speed: 3 }], precipitation: [{ value: 2, probability: 72.5 }],
    },
};
caiyunAir.result.alert = {
    status: 'ok', content: [{
        code: '0501', description: '预计当前至16时有大风。', pubtimestamp: forecastStart,
        alertId: 'fixture-caiyun-alert', title: '测试市气象台发布大风蓝色预警[IV/一般]',
        adcode: '320100', source: '国家预警信息发布中心', location: '测试市',
    }],
};
const minuteIssueTime = '2026-12-24T10:10+08:00';
let alertIssueTime = minuteIssueTime;
let alertPage;
let providerStatus = 200;
let providerPrefix = '';
const alertHTML = () => `<h1 class="c-submenu__location">测试市</h1>
    <div class="c-city-warning-events warning--orange"><h3>测试市气象台发布暴雨橙色预警信号</h3>
    <p>发布日期：${alertIssueTime}</p>
    <p class="warning-events__txt">未来六小时有暴雨。</p>
    <div class="warning-defense__txt"><p>1、远离河道。</p></div></div>`;

let caiyunHistoryUnavailable = false;
let caiyunHistoryLocation = caiyunAir.location;
const historyHourly = value => ({ status: 'ok', air_quality: { aqi: [{ value }] } });
const defaultHistoryHourly = historyHourly({ usa: 35, chn: 20 });
let caiyunHistoryHourly = defaultHistoryHourly;
let caiyunRealtime = caiyunAir;
let forecastLocation = caiyunAir.location;
let jsonProducts;
let qweatherAirResponse = qweatherAir;
let caiyunToken = 'fixture-only';
const caiyunMinutely = {
    status: 'ok', probability: [0.8, 0.34, 0.09, 0],
    description: '未来一小时有小雨', precipitation_2h: [0, 0.2, 14, 0, 0, 4, 5, 0.001],
};
const midnight = dailyStart + 86400;
const midnightApple = {
    currentWeather: { metadata: appleSourceMetadata, temperature: 20 },
    forecastDaily: { metadata: appleSourceMetadata, days: [
        { ...appleDay, forecastStart: dailyStart }, { ...appleDay, forecastStart: midnight },
    ] },
    forecastHourly: { metadata: appleSourceMetadata, hours: [
        { ...appleHour, forecastStart: midnight - 3600 }, { ...appleHour, forecastStart: midnight },
    ] },
};
const iso = seconds => new Date(seconds * 1000).toISOString();

function midnightForecast() {
    const qweather = structuredClone(qweatherFixtures);
    const caiyun = structuredClone(caiyunForecast);
    for (const product of Object.values(qweather)) product.updateTime = iso(midnight - 300);
    // Caiyun stores each field in its own array. Keep the second day and hour aligned.
    for (const product of Object.values(caiyun)) {
        for (const rows of Object.values(product)) {
            if (Array.isArray(rows)) rows.push(structuredClone(rows[0]));
        }
    }
    const { daily } = qweather['/v7/weather/10d'];
    daily.push({ ...daily[0], fxDate: '2026-07-17', tempMax: '32' });
    caiyun.daily.skycon[1].date = iso(midnight);
    caiyun.daily.temperature[1].max = 32;
    const { hourly } = qweather['/v7/weather/168h'];
    hourly[0].fxTime = iso(midnight - 3600);
    hourly.push({ ...hourly[0], fxTime: iso(midnight), temp: '23' });
    caiyun.hourly.skycon[0].datetime = hourly[0].fxTime;
    caiyun.hourly.skycon[1].datetime = hourly[1].fxTime;
    caiyun.hourly.temperature[1].value = 23;
    qweather['/v7/minutely/5m'].minutely = [
        { fxTime: iso(midnight - 300), precip: '0' }, { fxTime: iso(midnight), precip: '0.5' },
    ];
    return { qweather, caiyun };
}

const grid = await readFile(resolve(root, 'vendor/weatherkit/qweather-china-city-list-grid.json'));
let gridBody = grid;
let historyCode = '200';
let history = { level: '2', aqi: '75', primary: 'PM2.5', pm25: '55', pm10: '70', no2: '18', o3: '28', so2: '11', co: '0.7' };
let overnight;
let providerCalls = [];
const dedicatedHost = 'example.xy.qweatherapi.com';
let qweatherToken = 'fixture-only';
const sample = Buffer.from('WeatherKit 压缩响应');
const compressed = new Map([
    ['gzip', gzipSync(sample)],
    ['br', brotliCompressSync(sample)],
    ['zstd', zstdCompressSync(sample)],
    ['deflate', deflateSync(sample)],
    ['GZip', gzipSync(sample)],
    ['x-gzip', gzipSync(sample)],
    ['gzip, br', brotliCompressSync(gzipSync(sample))],
    ['identity', sample],
]);
const workerFixtures = new Map([
    ['json', ['application/json', ' { "count": 2, "data": [ 1, 2 ] } ']],
    ['numbers', ['application/json', '[1.0,-0.0,0.000001,1e-7,1e20,1e21,9007199254740993]']],
    ['integer-keys', ['application/json', '{"a":{"11":"b","2":"a","01":false},"0":3}']],
    ['index-boundary', ['application/json', '[{"x":0,"4294967295":1,"4294967294":2,"001":3,"1":4,"-0":5}]']],
    ['missing-colon-utf16', ['application/json', '{\r\n"☁🌧" 1}']],
    ['missing-value', ['application/json', '{"key":']],
    ['array-comma', ['application/json', '{"x":[1,]}']],
    ['bad-escape', ['application/json', '{"x":"\\z"}']],
    ['bad-exponent', ['application/json', '[1e]']],
    ['leading-zero', ['application/json', '[01]']],
    ['bad-fraction', ['application/json', '1.']],
    ['bad-minus', ['application/json', '[-]']],
    ['exponent-eof', ['application/json', '1e+']],
    ['key-eof', ['application/json', '{"x"']],
    ['string-eof', ['application/json', '{"x":"closed"']],
    ['decimals', ['application/json', '[0.12345678901234568,1.2345678901234567,22.225,0.025,25.555,1.0488440941042244e-5]']],
    ['trailing-comma', ['application/json', '{"value":1,}']],
    ['missing-colon', ['application/json', '{"value" 123}']],
    ['unclosed-array', ['application/json', '[1,2']],
    ['unclosed-object', ['application/json', '{"data":2']],
    ['invalid-string', ['application/json', '{"key":"unfinished']],
    ['trailing-data', ['application/json', '{"value":1} x']],
    ['bad-json', ['text/json', 'broken']],
    ['empty-json', ['application/json', '']],
    ['html-as-json', ['application/json', '<html><body>unavailable</body></html>']],
    ['timeout', ['text/plain', 'late']],
    ['utf8', ['text/plain', Buffer.from([0x61, 0xff, 0x62])]],
    ['binary', ['application/protobuf', Buffer.from([0x61, 0xff, 0x62])]],
]);
let appleRequest;
function workerFixture(key) {
    const [type, data] = workerFixtures.get(key) ?? ['application/octet-stream', compressed.get(key)];
    const headers = { 'content-type': type, etag: '"fixture"', 'set-cookie': 'test=example; Path=/' };
    if (compressed.has(key)) headers['content-encoding'] = key;
    return { data, headers };
}
const requests = [];
const fixture = createServer((req, res) => {
    const host = req.headers['x-fixture-host'];
    // Keep the reference on its pinned default while checking the Rust migration.
    const reference = Boolean(req.headers['x-fixture-reference']);
    const defaultHost = reference ? database.WeatherKit.Settings.API.QWeather.Host : 'api.qweather.com';
    const qweather = host === defaultHost || host === dedicatedHost;
    if (referenceWorker) {
        const chunks = [];
        requests.push({
            reference, host: host === defaultHost ? 'default-qweather' : host,
            method: req.method, url: req.url, headers: req.headers, chunks,
        });
        req.on('data', data => chunks.push(data));
    }
    const sendJSON = value => {
        const apple = host === 'weatherkit.apple.com';
        return res.writeHead(apple ? 200 : providerStatus, { 'content-type': 'application/json' })
            .end((apple ? '' : providerPrefix) + JSON.stringify(value));
    };
    const url = new URL(req.url, `https://${host}`);
    const scenario = url.searchParams.get('fixture');
    if (host === 'api.waqi.info' || host === 'api2.waqi.info') {
        assert.equal(req.headers.accept, 'application/json');
        if (req.method === 'POST') assert.equal(req.headers['content-type'], 'text/plain;charset=UTF-8');
    }
    if (host === 'api.caiyunapp.com') {
        providerCalls.push({ reference, product: url.pathname.split('/').at(-1), coordinates: url.pathname.split('/')[3], referer: req.headers.referer });
    } else if (qweather) {
        providerCalls.push({ reference, host, product: url.pathname, coordinates: url.searchParams.get('location') });
    }
    if (host === 'raw.githubusercontent.com' && url.pathname.endsWith('/qweather-china-city-list-grid.json')) {
        return res.writeHead(200, { 'content-type': 'application/json' }).end(gridBody);
    }
    if (qweather && url.pathname === '/v7/historical/air' &&
        url.searchParams.get('location') === '101190305' && req.headers['x-qw-api-key'] === qweatherToken) {
        if (!history) return res.writeHead(503).end();
        return sendJSON({ code: historyCode, fxLink: 'https://www.qweather.com/', airHourly: Array(24).fill(history) });
    }
    if (url.pathname === overnight?.outagePath) {
        if (overnight.apiError) return sendJSON(overnight.apiError);
        return res.writeHead(503).end();
    }
    if (host === 'www.qweather.com' && decodeURIComponent(url.pathname) === alertPath && url.search === '?from=AppleWeatherService') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' }).end(alertPage ?? alertHTML());
    } else if (qweather && qweatherFixtures[url.pathname] &&
        url.searchParams.get('location') === '119.5,32.125' && req.headers['x-qw-api-key'] === qweatherToken) {
        sendJSON({
            code: '200', fxLink: 'https://www.qweather.com/', updateTime: '2026-07-16T08:00:37+08:00',
            ...(overnight?.qweather ?? qweatherFixtures)[url.pathname],
        });
    } else if (qweather && url.pathname === '/weatheralert/v1/current/32.125/119.5' &&
        url.search === '?lang=zh-hans' && req.headers['x-qw-api-key'] === qweatherToken) {
        sendJSON(qweatherAlerts);
    } else if (qweather && url.pathname === '/airquality/v1/current/32.125/119.5' &&
        req.headers['x-qw-api-key'] === qweatherToken) {
        sendJSON(qweatherAirResponse);
    } else if (host === 'api2.waqi.info' && url.pathname === '/feed/geo:32.125;119.5/' &&
        url.searchParams.get('token') === 'fixture-only') {
        sendJSON({ status: 'ok', data: waqiStation });
    } else if (host === 'api.waqi.info' && url.pathname === '/mapq/nearest' &&
        url.searchParams.get('n') === '1' && url.searchParams.get('geo') === '1/32.125/119.5') {
        sendJSON({ d: [{ x: '123', nna: '测试站', geo: [32.13, 119.5], t: forecastStart, v: '104.9', pol: 'pm25' }] });
    } else if (host === 'api.waqi.info' && url.pathname === '/api/token/123') {
        sendJSON({ rxs: { status: 'ok', obs: [{ status: 'ok', msg: { token: 'fixture-station-token' } }] } });
    } else if (host === 'api.waqi.info' && url.pathname === '/api/feed/@123/aqi.json' && req.method === 'POST') {
        const chunks = [];
        req.on('data', chunk => chunks.push(chunk));
        req.on('end', () => {
            const form = new URLSearchParams(Buffer.concat(chunks).toString());
            if (form.get('token') !== 'fixture-station-token' || form.get('id') !== '123') {
                res.writeHead(400).end();
            } else {
                sendJSON({ rxs: { status: 'ok', obs: [{ status: 'ok', msg: waqiStation }] } });
            }
        });
    } else if (host === 'api.caiyunapp.com' && url.pathname === `/v2.6/${caiyunToken}/119.5,32.125/realtime`) {
        if (Array.isArray(caiyunRealtime)) {
            const count = providerCalls.filter(call => call.reference === reference && call.product === 'realtime').length;
            sendJSON(caiyunRealtime[count - 1] ?? caiyunRealtime.at(-1));
        } else sendJSON(caiyunRealtime);
    } else if (host === 'api.caiyunapp.com' && url.pathname.startsWith(`/v2.6/${caiyunToken}/119.5,32.125/`)) {
        const product = url.pathname.split('/').at(-1);
        if (product === 'hourly' && url.searchParams.get('hourlysteps') === '1') {
            if (caiyunHistoryUnavailable) return res.writeHead(503).end();
            return sendJSON({
                status: 'ok', location: caiyunHistoryLocation,
                result: { server_time: forecastStart, hourly: caiyunHistoryHourly },
            });
        }
        if (product in caiyunForecast) {
            const steps = product === 'daily' ? 'dailysteps' : 'hourlysteps';
            const firstHour = overnight ? midnight - 3600 : forecastStart + 3600;
            const begin = product === 'daily' ? dailyStart : firstHour;
            if (url.searchParams.get(steps) === '2' && url.searchParams.get('begin') === String(begin)) {
                return sendJSON({
                    status: 'ok', server_time: forecastStart, location: forecastLocation,
                    result: { server_time: forecastStart - 42, [product]: (overnight?.caiyun ?? caiyunForecast)[product] },
                });
            }
        }
        if (product !== 'minutely' || url.searchParams.get('unit') !== 'metric:v2') return res.writeHead(404).end();
        sendJSON({
            status: 'ok', server_time: overnight ? midnight + 17 : forecastStart + 17, location: forecastLocation,
            result: { minutely: caiyunMinutely },
        });
    } else if (host === 'weatherkit.apple.com' && url.pathname === '/fixture-encoding') {
        appleRequest = req.headers;
        if (scenario === 'timeout') return res;
        const { headers, data } = workerFixture(scenario);
        res.writeHead(200, headers).end(data);
    } else if (host === 'weatherkit.apple.com' && url.pathname === '/fixture-opaque') {
        sendJSON({ upstreamPath: url.pathname, duplicates: url.searchParams.getAll('a') });
    } else if (host === 'weatherkit.apple.com' && url.pathname === '/fixture-broken') {
        res.destroy();
    } else if (host === 'weatherkit.apple.com' && url.pathname === '/alertDetails/index.html') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' }).end(appleAlertPage);
    } else if (host === 'weatherkit.apple.com' && url.pathname.startsWith('/api/v1/airQualityScale/')) {
        sendJSON({ upstreamPath: url.pathname });
    } else if (host === 'weatherkit.apple.com' && url.pathname === appleWeather && url.searchParams.get('fixture') === 'flatbuffer-all') {
        res.writeHead(200, { 'content-type': 'application/vnd.apple.flatbuffer;messageType=WK3.Weather' })
            .end(sdkFixture);
    } else if (host === 'weatherkit.apple.com' && flatFixtures.has(scenario)) {
        res.writeHead(200, { 'content-type': `application/vnd.apple.flatbuffer;messageType=WK${url.pathname[6]}.Weather` })
            .end(flatFixtures.get(scenario));
    } else if (host === 'weatherkit.apple.com' && url.searchParams.get('fixture') === 'flatbuffer' &&
        /^\/api\/v[23]\/weather\//.test(url.pathname)) {
        const version = Number(url.pathname[6]);
        res.writeHead(200, { 'content-type': `application/vnd.apple.flatbuffer;messageType=WK${version}.Weather` })
            .end(binaryFixtures[version - 2]);
    } else if (host === 'weatherkit.apple.com' && url.pathname === appleWeather) {
        if (scenario === 'products-json') return sendJSON(jsonProducts);
        if (scenario === 'empty-forecasts') return sendJSON({ forecastDaily: {}, forecastHourly: {} });
        if (scenario === 'upper-json' || scenario === 'bom-json') {
            const data = JSON.stringify({ currentWeather: { temperature: 20, metadata: appleSourceMetadata } });
            const upper = scenario === 'upper-json';
            return res.writeHead(200, { 'content-type': upper ? 'Application/JSON' : 'application/json' })
                .end(upper ? data : '\uFEFF' + data);
        }
        if (overnight) return sendJSON(midnightApple);
        const matchingStart = url.searchParams.get('fixture') === 'no-forecast-match'
            ? String(dailyStart)
            : dailyStart;
        sendJSON({
            ...(url.searchParams.get('fixture') === 'air-empty' ? {
                airQuality: { metadata: appleSourceMetadata, pollutants: [], previousDayComparison: 'UNCHANGED', scale: 'EPA_NowCast.1' },
            } : {}),
            currentWeather: { temperature: 20, temperatureDewPoint: 12, metadata: appleSourceMetadata, appleField: 42 },
            forecastDaily: { metadata: appleSourceMetadata, days: [
                { ...appleDay, forecastStart: matchingStart, daytimeForecast: { ...appleDay.daytimeForecast, appleField: 42 } },
                { forecastStart: dailyStart + 86400, temperatureMax: 25 },
            ] },
            forecastHourly: { metadata: appleSourceMetadata, hours: [
                appleHour,
                { forecastStart: forecastStart + 7200, temperature: 22 },
            ] },
            weatherAlerts: appleWarnings,
            opaqueRoot: { value: 'retained' },
        });
    } else if (host === 'weatherkit.apple.com' && url.pathname.startsWith('/api/v1/availability/')) {
        if (scenario === '503') return res.writeHead(503, { 'content-type': 'application/json' }).end('["currentWeather"]');
        if (scenario === 'bad') return res.writeHead(200, { 'content-type': 'application/json' }).end('broken');
        if (scenario === 'object') return res.writeHead(200, { 'content-type': 'application/json' }).end(' { "a": true } ');
        sendJSON(['currentWeather', 'opaque', 'opaque']);
    } else {
        res.writeHead(404).end();
    }
    return res;
});

const children = [];
async function start(command, args, options) {
    const child = spawn(command, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] });
    children.push(child);
    return new Promise((resolve, reject) => {
        let output = '';
        const timer = setTimeout(() => reject(new Error(`Service did not start: ${output}`)), 30000);
        const read = chunk => {
            output += chunk;
            const match = output.match(/WeatherKit listening on (http:\/\/127\.0\.0\.1:\d+)/);
            if (match) {
                clearTimeout(timer);
                resolve(match[1]);
            }
        };
        child.stdout.on('data', read);
        child.stderr.on('data', read);
        child.once('error', error => { clearTimeout(timer); reject(error); });
        child.once('exit', () => { clearTimeout(timer); reject(new Error(output)); });
    });
}

function get(base, path, headers, method = 'GET', data) {
    return new Promise((resolve, reject) => {
        const req = request(`${base}${path}`, { method, headers: { Host: new URL(origin).host, ...headers } }, res => {
            const chunks = [];
            res.on('data', chunk => chunks.push(chunk));
            res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) }));
            res.on('error', reject);
        });
        req.setTimeout(10000, () => req.destroy(new Error(`Timeout on ${path}`)));
        req.on('error', reject);
        req.end(data);
    });
}

// Exercise the actual Worker runtime for every product fixture. Only export the
// existing storage and defaults so the wrapper can provision the same inputs.
async function workerReference(script, runtime, port) {
    const { Miniflare, Response, convertV4MiniflareOptions } = require(resolve(runtime));
    const bundle = await readFile(script, 'utf8');
    const wrapper = await readFile(resolve(root, 'scripts/worker-reference.mjs'), 'utf8');
    const worker = new Miniflare(convertV4MiniflareOptions({ cf: false, workers: [{
        name: 'weatherkit-products',
        modulesRoot: runDir,
        modules: [
            { type: 'ESModule', path: resolve(runDir, 'test.mjs'), contents: wrapper },
            { type: 'ESModule', path: resolve(runDir, 'Hono.js'), contents: bundle + '\nexport { Storage, database_default };' },
        ],
        compatibilityDate: '2025-11-21',
        compatibilityFlags: ['nodejs_compat'],
        async outboundService(request) {
            const url = new URL(request.url);
            const headers = Object.fromEntries(request.headers);
            headers['x-fixture-host'] = url.hostname;
            headers['x-fixture-reference'] = '1';
            delete headers['transfer-encoding'];
            const reply = await get('http://127.0.0.1:' + port, url.pathname + url.search, headers, request.method,
                Buffer.from(await request.arrayBuffer()));
            for (const name of ['date', 'connection', 'keep-alive', 'transfer-encoding']) delete reply.headers[name];
            return new Response(reply.body, { status: reply.status, headers: reply.headers });
        },
    }] }));
    return {
        async fetch(path, headers, settings, instance) {
            const url = new URL(path, 'https://' + (headers?.Host ?? new URL(origin).host));
            const input = { ...headers, 'x-fixture-settings': encodeURIComponent(JSON.stringify({ settings, clock, instance })) };
            const response = await worker.dispatchFetch(url, { headers: input });
            const body = Buffer.from(await response.arrayBuffer());
            return { body, headers: Object.fromEntries(response.headers), status: response.status };
        },
        dispose: () => worker.dispose(),
    };
}

const transportHeaders = new Set(['connection', 'date', 'content-length', 'transfer-encoding', 'mf-content-encoding']);
const requestExclusions = new Set([
    ...transportHeaders, 'cf-worker', 'host', 'x-fixture-host', 'x-fixture-reference', 'x-real-ip', 'x-forwarded-for',
]);

function relevantHeaders(headers, excluded) {
    return Object.keys(headers).filter(name => !excluded.has(name)).sort().map(name => [name, String(headers[name])]);
}

function upstreamRequests(reference) {
    return requests.filter(call => call.reference === reference).map(call => JSON.stringify([
        call.host, call.method, call.url, relevantHeaders(call.headers, requestExclusions),
        Buffer.concat(call.chunks).toString('base64'),
    ])).sort();
}

const totals = { exact: 0, icons: 0, requests: 0 };
function compareWire(actual, expected) {
    const sent = upstreamRequests(false);
    const wanted = upstreamRequests(true);
    assert.equal(sent.length, wanted.length, 'upstream request count');
    // Avoid printing authorization headers or token-bearing URLs on failure.
    assert.ok(sent.every((value, i) => value === wanted[i]), 'upstream request bytes differ');
    totals.requests += sent.length;
    assert.deepEqual(relevantHeaders(actual.headers, transportHeaders), relevantHeaders(expected.headers, transportHeaders));
    if (actual.body.equals(expected.body)) {
        totals.exact++;
        return;
    }
    // A same-length origin keeps FlatBuffer offsets and padding observable.
    const local = origin + '/assets/providers/';
    const normalized = Buffer.from(actual.body.toString('latin1').replaceAll(local, upstreamAssets), 'latin1');
    assert.equal(normalized.length, expected.body.length, 'response length');
    const offset = normalized.findIndex((byte, i) => byte !== expected.body[i]);
    assert.equal(offset, -1, 'first differing response byte');
    totals.icons++;
}

let referenceWorker;
// Node Fetch has different decoding rules from workerd. Use the actual Wrangler
// bundle with a synthetic outbound service to cover the Worker transport.
async function verifyWorker(rust, script, runtime) {
    const { Miniflare, Response, convertV4MiniflareOptions } = require(resolve(runtime));
    const scriptPath = resolve(script);
    let workerRequest;
    const worker = new Miniflare(convertV4MiniflareOptions({ cf: false, workers: [{
        name: 'weatherkit',
        modules: true,
        modulesRoot: dirname(scriptPath),
        scriptPath,
        compatibilityDate: '2025-11-21',
        compatibilityFlags: ['nodejs_compat'],
        async outboundService(request) {
            const url = new URL(request.url);
            assert.equal(url.hostname, 'weatherkit.apple.com');
            assert.equal(url.pathname, '/fixture-encoding');
            workerRequest = Object.fromEntries(request.headers);
            const key = url.searchParams.get('fixture');
            if (key === 'timeout') await new Promise(resolve => setTimeout(resolve, 5500));
            const { data, headers } = workerFixture(key);
            return new Response(data, { headers });
        },
    }] }));
    let failures = 0;
    try {
        for (const key of [...compressed.keys(), ...workerFixtures.keys()]) {
            const path = '/weatherkit.apple.com/fixture-encoding?fixture=' + encodeURIComponent(key);
            const headers = { 'accept-encoding': 'gzip, deflate, br, zstd', cookie: 'test=client' };
            if (key !== 'identity') headers['user-agent'] = 'Fixture';
            workerRequest = appleRequest = undefined;
            const [response, actual] = await Promise.all([
                worker.dispatchFetch('https://weatherkit.example' + path, { headers }),
                get(rust, path, headers),
            ]);
            const expected = Buffer.from(await response.arrayBuffer());
            try {
                assert.equal(actual.status, response.status);
                for (const name of ['accept-encoding', 'user-agent', 'cookie', 'accept', 'sec-fetch-mode']) {
                    assert.equal(appleRequest[name], workerRequest[name], name);
                }
                assert.equal(actual.headers['content-type'], response.headers.get('content-type') ?? undefined, 'content-type');
                if (response.ok) {
                    for (const name of ['content-encoding', 'etag', 'set-cookie']) {
                        assert.equal(actual.headers[name]?.toString(), response.headers.get(name) ?? undefined, name);
                    }
                }
                assert.deepEqual(actual.body, expected);
                console.log('WORKER ' + key);
            } catch (error) {
                console.error('FAIL Worker ' + key, error.message);
                failures++;
            }
        }
    } finally {
        await worker.dispose();
    }
    return failures;
}

try {
    fixture.listen(0, '127.0.0.1');
    await once(fixture, 'listening');
    const port = String(fixture.address().port);
    const env = {
        PATH: process.env.PATH, HOME: process.env.HOME, TZ: process.env.TZ,
    };
    const preload = `const fetchNative = globalThis.fetch;
        globalThis.fetch = (input, options) => {
            const original = new URL(input);
            const local = new URL('http://127.0.0.1:${port}');
            local.pathname = original.pathname;
            local.search = original.search;
            const headers = new Headers(options?.headers);
            headers.set('x-fixture-host', original.hostname);
            headers.set('x-fixture-reference', '1');
            return fetchNative(local, { ...options, headers });
        };`;
    if (process.argv.length === 5) referenceWorker = await workerReference(process.argv[3], process.argv[4], port);
    async function getReference(path, headers, settings, instance) {
        if (referenceWorker) return referenceWorker.fetch(path, headers, settings, instance);
        const requestHeaders = { Host: new URL(origin).host, ...headers };
        // Upstream settings and Rewrite globals mutate during processing. Start fresh for each fixture.
        const worker = new Worker(new URL('./parity-reference.mjs', import.meta.url), {
            workerData: { source, runDir, url: new URL(path, `https://${requestHeaders.Host}`).href, headers: requestHeaders },
            execArgv: ['--import', `data:text/javascript,${encodeURIComponent(preload)}`],
            env, stdout: true, stderr: true,
        });
        worker.stdout.resume();
        worker.stderr.resume();
        try {
            const [response] = await Promise.race([
                once(worker, 'message', { signal: AbortSignal.timeout(10000) }),
                once(worker, 'exit').then(([code]) => { throw new Error(`Reference worker exited with code ${code}`); }),
            ]);
            return { ...response, body: Buffer.from(response.body) };
        } finally {
            await worker.terminate();
        }
    }
    const startRust = configPath => start('cargo', ['test', '--locked', '--', 'benchmark_proxy_listener', '--ignored', '--nocapture'], {
        cwd: root, detached: true,
        env: {
            ...env, TZ: 'Asia/Shanghai', WEATHERKIT_BENCH_CONFIG: configPath,
            ...(referenceWorker ? { WEATHERKIT_BENCH_TIMESTAMP: String(clock) } : {}),
            WEATHERKIT_BENCH_PORT: '0', WEATHERKIT_BENCH_UPSTREAM_PORT: port,
        },
    });
    const rust = await startRust();
    const instances = new Map();
    const store = resolve(runDir, 'box.dat');
    // Uppercase fields in product fixtures describe the server configuration.
    // Send only the Apple URL. Client override tests instead send the literal input.
    async function configure(path, options) {
        const url = new URL(path, origin);
        const settings = options.settings ?? {};
        if (!options.literal) {
            for (const [key, value] of [...url.searchParams]) {
                if (!/^[A-Z]/.test(key)) continue;
                const fields = key.split('.');
                const last = fields.pop();
                let group = settings;
                for (const field of fields) group = group[field] ??= Object.create(null);
                group[last] = value;
                url.searchParams.delete(key);
            }
            path = url.pathname + url.search;
        }
        await writeFile(store, JSON.stringify({ iRingo: { WeatherKit: { Settings: settings } } }));
        if (!Object.keys(settings).length) return { path, settings, server: rust, instance: 0 };
        const key = JSON.stringify(settings);
        if (!instances.has(key)) {
            if (instances.size === 8) {
                const [first, { child }] = instances.entries().next().value;
                instances.delete(first);
                const closed = once(child, 'close');
                process.kill(-child.pid, 'SIGTERM');
                await closed;
            }
            const configPath = resolve(runDir, 'settings.json');
            await writeFile(configPath, JSON.stringify({ Database: settings }));
            const server = await startRust(configPath);
            // An ephemeral port can be reused after the old child exits.
            instances.set(key, { server, child: children.at(-1), id: children.length });
        }
        const { server, id } = instances.get(key);
        return { path, settings, server, instance: id };
    }
    let mismatches = process.argv.length === 5 ? await verifyWorker(rust, ...process.argv.slice(3)) : 0;
    async function compare(name, path, fields, options = {}) {
        const { status = 200, headers } = options;
        try {
            const input = await configure(path, options);
            requests.length = 0;
            const [expected, actual] = await Promise.all([
                getReference(input.path, headers, input.settings, input.instance),
                get(input.server, input.path, headers),
            ]);
            if (referenceWorker) compareWire(actual, expected);
            assert.equal(expected.status, status, `official status (expected ${status}, got ${expected.status})`);
            assert.equal(actual.status, expected.status);
            assert.deepEqual(fields(actual), fields(expected, true));
            console.log(`PASS ${name}`);
        } catch (error) {
            console.error(`FAIL ${name}\n${error.message}`);
            mismatches += 1;
        }
    }
    const json = response => JSON.parse(response.body);
    const normalizeWeather = (body, reference) => {
        for (const product of Object.values(body)) {
            const metadata = product?.metadata;
            if (reference && typeof metadata?.providerLogo === 'string') {
                metadata.providerLogo = metadata.providerLogo.replace(
                    /^https:\/\/raw\.githubusercontent\.com\/NSRingo\/WeatherKit\/main\/images\/icon\/(v[23]\/(?:ColorfulClouds|WAQI|WeatherOL)\.png)$/,
                    `${origin}/assets/providers/$1`,
                );
            }
            if (metadata?.readTime === undefined) continue;
            // Compare each clock fallback with its own sample, even across a second boundary.
            const missingReport = product === body.currentWeather
                && caiyunRealtime?.result && caiyunRealtime.result.server_time == null;
            if (metadata.providerName === '彩云天气' && (metadata.temporarilyUnavailable || missingReport)) {
                assert.equal(metadata.reportedTime, metadata.readTime);
                metadata.reportedTime -= metadata.readTime;
            }
            metadata.expireTime -= metadata.readTime;
            delete metadata.readTime;
        }
        return body;
    };
    const weatherJson = (response, reference) => normalizeWeather(json(response), reference);
    const qweatherJson = product => (response, reference) => {
        const body = weatherJson(response, reference);
        const metadata = body[product].metadata;
        assert.deepEqual([metadata.latitude, metadata.longitude], [32.125, 119.5]);
        return body;
    };
    const binary = sdk => ({ body, headers }) => {
        assert.match(headers['content-type'], /^application\/vnd\.apple\.flatbuffer/);
        return sdk.Weather.getRootAsWeather(new ByteBuffer(body));
    };
    globalThis.require = require;
    const { default: WeatherKit } = await import(pathToFileURL(resolve(source, 'src/class/WeatherKit.mjs')));
    const fullWeather = version => (response, reference) => {
        assert.match(response.headers['content-type'], /^application\/vnd\.apple\.flatbuffer/);
        const body = WeatherKit.getProcessor('v' + version).decode(new ByteBuffer(response.body), database.WeatherKit.Settings.DataSets);
        return normalizeWeather(body, reference);
    };
    async function checkRust(name, path, validate, headers) {
        try {
            await validate(await get(rust, path, headers));
            console.log(`LOCAL ${name}`);
        } catch (error) {
            console.error(`FAIL ${name}\n${error.message}`);
            mismatches += 1;
        }
    }
    async function checkSite(path, mime, validate) {
        await checkRust(`Rust site ${path}`, path, response => {
            assert.equal(response.status, 200);
            assert.equal(response.headers['content-type'], `${mime}; charset=utf-8`);
            assert.equal(response.headers['x-content-type-options'], 'nosniff');
            const text = response.body.toString();
            assert.doesNotMatch(text, /@@[\w.]+@@/);
            validate(text);
        });
    }
    const modulePaths = clients.map(ext => `/modules/WeatherKit.${ext}`);
    const checkModuleLinks = text => {
        for (const path of modulePaths) assert.ok(text.includes(origin + path));
    };
    await checkSite('/llms.txt', 'text/plain', checkModuleLinks);
    await checkSite('/index.md', 'text/markdown', checkModuleLinks);
    const styles = ['home.min.css'];
    const scripts = ['home.min.js', 'route-bootstrap.min.js'];
    await checkSite('/', 'text/html', html => {
        checkModuleLinks(html);
        assert.equal([...html.matchAll(/src="data:image\/png;base64,[A-Za-z0-9+/=]+"/g)].length, clients.length);
        for (const file of [...styles, ...scripts]) assert.ok(html.includes('/assets/' + file));
    });
    await checkRust('no minified homepage alias', '/index.min.html', ({ status }) => {
        assert.equal(status, 404);
    }, { Host: 'alternate.example:8443' });
    for (const path of modulePaths) {
        await checkSite(path, 'text/plain', text => {
            assert.ok(text.includes(origin + '/api/'));
            assert.doesNotMatch(text, /#!arguments|\[Argument\]|compat_arguments|DataSets|\.Provider|\.Token/);
            const lines = text.split('\n');
            for (const api of ['v1/airQualityScale', 'v2/weather', 'v3/weather']) {
                const escaped = api.replace('/', '\\/');
                assert.ok(lines.some(line => line.includes(`api\\/${escaped}\\/`)), api);
                assert.ok(text.includes(`${origin}/api/${api}/`), api);
            }
            assert.equal(lines.filter(line => line.includes(origin + '/api/v1/weatherAlerts?')).length, 2);
            const alertRules = lines
                .filter(line => line.includes('api\\/v1\\/weatherAlerts'))
                .map(line => {
                    const [, pattern, flags] = line.match(/(\^https\?[^$]+\$)(?:\/([a-z]+))?/);
                    return new RegExp(pattern, flags);
                });
            const alertsUrl = 'https://weatherkit.apple.com/api/v1/weatherAlerts?';
            for (const alertsId of [id, '32.125,119.5']) {
                const query = `lang=zh-CN&ids=${alertsId}&party=qweather`;
                const url = alertsUrl + query;
                assert.deepEqual(alertRules.flatMap(rule => rule.exec(url)?.slice(1) ?? []), [query], url);
            }
            for (const url of [
                `${alertsUrl}ids=${id}&lang=zh-CN`,
                `${alertsUrl}ids=32.125,119.5&lang=zh-CN`,
                `${alertsUrl}lang=zh-CN&ids=32.125%2C119.5`,
                `${alertsUrl}lang=zh-CN&ids=32.125%2c119.5`,
                `${alertsUrl}lang=zh-CN&ids=apple-identifier`,
                `${alertsUrl.replace('weatherAlerts', 'WEATHERALERTS')}lang=zh-CN&ids=${id}`,
            ]) {
                for (const rule of alertRules) assert.equal(rule.test(url), false, url);
            }
        });
    }
    for (const path of ['/modules', '/modules/']) {
        await checkRust(`module directory redirect ${path}`, path, ({ status, headers }) => {
            assert.equal(status, 302);
            assert.equal(headers.location, '/#install');
        });
    }
    await checkRust('unlisted module is 404', '/modules/unknown', ({ status }) => assert.equal(status, 404));
    const icons = ['egern', 'loon', 'shadowrocket', 'stash', 'surge'].map(name => `icons/${name}.png`);
    for (const file of [...styles, ...scripts]) {
        const path = '/assets/' + file;
        const source = file.replace('.min.', '.');
        await checkRust(`Rust site ${path}`, path, async ({ status, headers, body }) => {
            assert.equal(status, 200);
            assert.equal(headers['cache-control'], 'public, max-age=86400');
            const mime = scripts.includes(file) ? 'text/javascript' : 'text/css';
            assert.equal(headers['content-type'], mime + '; charset=utf-8');
            const original = await readFile(resolve(root, 'assets', source));
            assert.ok(body.length > 0 && body.length < original.length);
            if (scripts.includes(file)) assert.deepEqual((await get(rust, '/assets/' + source)).body, body);
        });
    }
    for (const filename of ['favicon.ico', 'favicon.svg', ...icons]) {
        const path = filename.startsWith('favicon.') ? `/${filename}` : `/assets/${filename}`;
        await checkRust(`Rust site ${path}`, path, async ({ status, headers, body }) => {
            assert.equal(status, 200);
            assert.deepEqual(body, await readFile(resolve(root, 'assets', filename)));
            assert.equal(headers['cache-control'], filename.startsWith('icons/')
                ? 'public, max-age=604800, immutable'
                : 'public, max-age=86400');
        });
    }
    for (const coding of ['gzip', 'br']) {
        const path = '/weatherkit.apple.com/fixture-encoding?fixture=' + encodeURIComponent(coding);
        await compare('Fetch decoding ' + coding, path, ({ headers, body }) => ({
            body, encoding: headers['content-encoding'], etag: headers.etag, vary: headers.vary,
        }), { headers: { 'Accept-Encoding': 'gzip, br, zstd' } });
    }
    await compare('availability capability list', '/api/v1/availability/zh-Hans-CN/32.125/119.5', json);
    await compare('unprefixed Apple passthrough on branded host', '/fixture-opaque?a=1&a=2', json);
    const explicitPath = '/weatherkit.apple.com/fixture-opaque?a=1&a=2';
    await compare('explicit Apple passthrough on branded host', explicitPath, json);
    const alternateHost = { Host: 'alternate.example:8443' };
    await checkRust('explicit Apple path on alternate host', explicitPath, response => {
        assert.equal(response.status, 200);
        assert.deepEqual(json(response).duplicates, ['1', '2']);
    }, alternateHost);
    for (const path of ['/fixture-opaque', '/api/v1/weatherAlerts']) {
        await checkRust('unprefixed path on alternate host ' + path, path,
            response => assert.equal(response.status, 404), alternateHost);
    }
    const brokenPath = '/weatherkit.apple.com/fixture-broken';
    // The official adapter rejects with a string. Miniflare generates its own
    // stack page outside Hono, so only the failure status has a common contract.
    const disconnected = await getReference(brokenPath, {}, {}, 0);
    assert.equal(disconnected.status, 500);
    if (referenceWorker) assert.match(disconnected.body.toString(), /Network connection lost/);
    await checkRust('unavailable upstream reports a generic body', brokenPath, ({ status, body }) => {
        assert.equal(status, 500);
        assert.equal(body.toString(), 'Internal Server Error');
    });
    const availabilityPath = '/api/v1/availability/zh-CN/32/119?fixture=';
    await compare('availability still merges a 503 array', availabilityPath + '503', json, { status: 503 });
    await compare('non-array availability JSON', availabilityPath + 'object', response => response.body);
    await compare('malformed availability JSON', availabilityPath + 'bad', response => response.status, { status: 500 });
    const alertDetails = `/api/v1/weatherAlerts?lang=zh-CN&ids=${id}`;
    for (const site of ['https://alternate.example', 'https://weatherkit.apple.com', 'null']) {
        await compare('Worker alert CORS ' + site, alertDetails, ({ headers }) => ({
            allow: headers['access-control-allow-origin'], cache: headers['cache-control'], vary: headers.vary,
        }), { headers: { Origin: site } });
    }
    for (const timestamp of [minuteIssueTime, '2026-12-24T02:10Z', '2026-12-24T10:10:00+0800']) {
        alertIssueTime = timestamp;
        await compare(`QWeather Web Apple alert details at ${timestamp}`, alertDetails, response => {
            const alerts = json(response);
            assert.equal(alerts.length, 1);
            assert.equal(alerts[0].issuedTime, '2026-12-24T02:10:00.000Z');
            return alerts;
        });
    }
    for (const [test, page] of [
        ['129 alerts', alertHTML().repeat(129)],
        ['invalid UTF-8 before valid alert', Buffer.concat([Buffer.of(255), Buffer.from(alertHTML())])],
        ['oversized alert page', alertHTML() + ' '.repeat(2 * 1024 * 1024)],
    ]) {
        alertPage = page;
        await compare('QWeather Web ' + test, alertDetails, response => json(response).length);
    }
    alertPage = undefined;
    for (const [status, prefix] of [[503, ''], [200, '\uFEFF']]) {
        providerStatus = status;
        providerPrefix = prefix;
        for (const provider of ['QWeather', 'ColorfulClouds']) {
            await compare(provider + ' HTTP ' + status + ' with valid weather JSON', appleWeather +
                '?dataSets=currentWeather&country=CN&Weather.Provider=' + provider + '&API.QWeather.Token=fixture-only&API.ColorfulClouds.Token=fixture-only',
                (response, reference) => {
                    const weather = weatherJson(response, reference);
                    assert.equal(weather.currentWeather.temperature, provider === 'QWeather' ? 26 : 27);
                    return weather;
                });
        }
        await compare('QWeather HTTP ' + status + ' with valid alert JSON',
            '/api/v1/weatherAlerts?ids=32.125,119.5&lang=zh-Hans&API.QWeather.Token=fixture-only', json);
    }
    providerStatus = 200;
    providerPrefix = '';
    const compactIssueTime = alertIssueTime;
    alertIssueTime = '2026-12-24T10:10:00+2460';
    await compare('QWeather Web discards an alert with an invalid UTC offset', alertDetails, response => {
        const alerts = json(response);
        assert.deepEqual(alerts, []);
        return alerts;
    });
    alertIssueTime = compactIssueTime;
    await compare('Apple alert detail page preserves Apple HTML',
        `/alertDetails/index.html?lang=zh-CN&ids=${id}`, ({ body, headers }) => {
            assert.equal(body.toString(), appleAlertPage);
            return headers['content-type'];
        });
    await compare('WK3 JSON QWeather Web alert summary, merge and links', `${appleWeather}?dataSets=weatherAlerts`, json);
    const alertParameters = 'lang=zh-CN&ids=32.125,119.5&API.QWeather.Token=fixture-only&API.ColorfulClouds.Token=fixture-only';
    for (const provider of ['QWeatherWeb', 'QWeather', 'ColorfulClouds', 'WeatherKit', 'ColorfulCloudsV3CAP']) {
        await compare(`coordinate alert details via ${provider}`,
            `/api/v1/weatherAlerts?${alertParameters}&WeatherAlerts.Provider=${provider}`, json);
    }
    await compare('unlisted CAP provider uses the official page fallback',
        appleWeather + '?dataSets=weatherAlerts&WeatherAlerts.Provider=ColorfulCloudsV3CAP', json);
    for (const provider of ['QWeather', 'ColorfulClouds']) {
        await compare(`WK3 JSON ${provider} alert summary when the provider fails`,
            `${appleWeather}?dataSets=weatherAlerts&WeatherAlerts.Provider=${provider}&API.QWeather.Token=offline&API.ColorfulClouds.Token=offline`, json);
    }
    for (const product of ['currentWeather', 'forecastDaily', 'forecastHourly', 'forecastNextHour']) {
        await compare(`WK3 JSON QWeather ${product}`,
            `${appleWeather}?dataSets=${product}&${weatherParameters}`, qweatherJson(product));
    }
    await compare('WK3 JSON QWeather forecast metadata without matching times',
        `${appleWeather}?dataSets=forecastDaily&fixture=no-forecast-match&${weatherParameters}`, qweatherJson('forecastDaily'));
    caiyunToken = database.WeatherKit.Settings.API.ColorfulClouds.Token;
    for (const [label, parameter] of [['omitted', ''], ['empty', '&API.ColorfulClouds.Token=']]) {
        await compare(`WK3 JSON ColorfulClouds default with ${label} token`,
            `${appleWeather}?dataSets=currentWeather&country=CN${parameter}`, (response, reference) => {
                const weather = weatherJson(response, reference);
                assert.equal(weather.currentWeather.temperature, 27);
                return weather;
            });
    }
    const current = appleWeather + '?dataSets=currentWeather&country=CN';
    for (const [field, settings] of [
        ['DataSets', { DataSets: [] }],
        ['Weather.Replace', { Weather: { Replace: [] } }],
    ]) {
        providerCalls = [];
        await compare(`empty server ${field} clears the default`, current, (response, reference) => {
            const weather = weatherJson(response, reference);
            assert.equal(weather.currentWeather.temperature, 20);
            assert.deepEqual(providerCalls.filter(call => call.reference === Boolean(reference)), []);
            return weather;
        }, { settings });
    }
    const legacyHost = database.WeatherKit.Settings.API.QWeather.Host;
    await compare('Caiyun with an unused legacy QWeather host',
        current + '&Weather.Provider=ColorfulClouds&API.QWeather.Host=' + legacyHost,
        (response, reference) => {
            const weather = weatherJson(response, reference);
            assert.equal(weather.currentWeather.temperature, 27);
            return weather;
        });
    providerCalls = [];
    await compare('QWeather dedicated API host', appleWeather + '?dataSets=currentWeather&' + weatherParameters + '&API.QWeather.Host=' + dedicatedHost,
        (response, reference) => {
            const weather = weatherJson(response, reference);
            assert.equal(weather.currentWeather.temperature, 26);
            return weather;
        });
    assert.deepEqual(providerCalls.map(call => call.host), [dedicatedHost, dedicatedHost]);
    qweatherToken = database.WeatherKit.Settings.API.QWeather.Token;
    for (const [label, parameter] of [['omitted', ''], ['empty', '&API.QWeather.Token=']]) {
        await compare('QWeather built-in default with ' + label + ' token', current + '&Weather.Provider=QWeather' + parameter,
            (response, reference) => {
                const weather = weatherJson(response, reference);
                assert.equal(weather.currentWeather.temperature, 26);
                return weather;
            });
        await compare('QWeather built-in alert default with ' + label + ' token',
            '/api/v1/weatherAlerts?lang=zh-CN&ids=32.125,119.5&WeatherAlerts.Provider=QWeather' + parameter, response => {
                const alerts = json(response);
                assert.equal(alerts.length, 1);
                return alerts;
            });
    }
    qweatherToken = 'fixture-only';
    for (const query of ['Weather.Provider=WeatherKit', 'Weather.Provider=QWeather&API.QWeather.Token=fixture-only',
        'DataSets=airQuality', 'DataSets=', 'DataSets=[]', 'Weather.Replace=HK,US', 'Weather.Replace=',
        'Weather.Replace=cn', 'Weather.Provider=', 'DataSets[0]=airQuality', 'API.QWeather.Host=',
        'AirQuality.Current.Index.ForceCNPrimaryPollutants=0', 'AirQuality.Calculate.AllowOverRange=1',
        'Weather.Provider=QWeather&API.QWeather.Token=fixture-only==']) {
        await compare('ignored query ' + query, current + '&' + query, weatherJson, { literal: true });
    }
    for (const argument of ['', 'Weather.Provider=WeatherKit']) {
        await compare('ignored argument header ' + argument, current + '&' + weatherParameters, weatherJson,
            { literal: true, headers: { '$argument': argument } });
    }
    caiyunToken = 'fixture-only';
    for (const scenario of ['upper-json', 'bom-json']) {
        await compare('WK3 ' + scenario, current + '&fixture=' + scenario + '&' + weatherParameters, weatherJson);
    }
    await compare('WK3 empty forecast objects', appleWeather + '?dataSets=forecastDaily,forecastHourly&fixture=empty-forecasts&' + weatherParameters, weatherJson);
    const missingForecasts = appleWeather + '?fixture=products-json&dataSets=forecastNextHour,forecastHourly,forecastDaily&' + weatherParameters;
    for (const value of [null, false, 0, '', {}, []]) {
        jsonProducts = { forecastNextHour: value, forecastDaily: { days: value }, forecastHourly: { hours: value } };
        await compare('WK3 JSON forecast fields set to ' + JSON.stringify(value), missingForecasts, weatherJson);
    }
    for (const row of [null, { forecastStart: null }, { forecastStart: String(forecastStart) }]) {
        jsonProducts = { forecastDaily: { days: [row] }, forecastHourly: { hours: [row] } };
        await compare('WK3 JSON forecast row ' + JSON.stringify(row), missingForecasts, weatherJson);
    }
    await compare('WK3 JSON ColorfulClouds minute timestamps, probabilities and transitions',
        `${appleWeather}?dataSets=forecastNextHour&country=CN&NextHour.Provider=ColorfulClouds&API.ColorfulClouds.Token=fixture-only`, weatherJson);
    for (const product of ['currentWeather', 'forecastDaily', 'forecastHourly']) {
        await compare(`WK3 JSON ColorfulClouds ${product}`,
            `${appleWeather}?dataSets=${product}&country=CN&Weather.Provider=ColorfulClouds&Weather.Replace=CN&API.ColorfulClouds.Token=fixture-only`, weatherJson);
    }
    for (const [locale, scale] of [['zh-CN', 'CN.AQHI.1'], ['zh-Hant-HK', 'HK.AQHI.3'], ['en-Latn-AU', 'HK.AQHI'], ['en-US', 'EPA_NowCast.3'], ['fr-FR', 'HK.AQHI.1'],
        ['zh--CN', 'CN.AQHI.1'], ['-en', 'HK.AQHI.1'], ['en-', 'HK.AQHI.1'], ['en', '.1']]) {
        const path = `/api/v1/airQualityScale/${locale}/${scale}`;
        await compare(path, path, response => ({ body: json(response), cacheControl: response.headers['cache-control'] }));
    }
    // Keep the complete wire layout. Only the read clock and its derived
    // expiration can differ when the two requests straddle a second boundary.
    function forecastBytes(response, version, products) {
        const sdk = version === 2 ? WK2 : WK3;
        const bytes = Buffer.from(response.body);
        const weather = sdk.Weather.getRootAsWeather(new ByteBuffer(bytes));
        const metadataFields = sdk.Schema.tables.Metadata.map(item => item.name);
        for (const product of products) {
            const metadata = weather[product]().metadata();
            const readTime = metadata.readTime();
            for (const field of ['readTime', 'expireTime']) {
                const slot = metadataFields.indexOf(field);
                const offset = metadata.bb.__offset(metadata.bb_pos, 4 + slot * 2);
                assert.ok(slot >= 0 && offset > 0);
                bytes.writeUInt32LE(metadata[field]() - readTime, metadata.bb_pos + offset);
            }
        }
        return bytes;
    }
    for (const version of [2, 3]) {
        const path = appleWeather.replace('/v3/', `/v${version}/`);
        const currentPath = `${path}?fixture=flatbuffer&dataSets=currentWeather&${weatherParameters}`;
        await compare(`WK${version} FlatBuffer QWeather current weather`, currentPath, (response, reference) => {
            const weather = fullWeather(version)(response, reference);
            assert.equal(weather.currentWeather.metadata.providerName, '和风天气');
            return { weather, bytes: forecastBytes(response, version, ['currentWeather']) };
        });
        await compare(`WK${version} FlatBuffer exact unchanged body`,
            `${path}?fixture=flatbuffer&dataSets=news&${weatherParameters}`, ({ body }) => body);
    }
    const decodeWk3Weather = response => WK3.Codec.decode('Weather', binary(WK3)(response));
    const wk3Weather = (response, reference) => normalizeWeather(decodeWk3Weather(response), reference);
    const qweatherForecasts = {
        forecastDaily: forecast => assert.equal(forecast.days[0].temperatureMax, 30),
        forecastHourly: forecast => assert.equal(forecast.hours[0].temperature, 26),
        forecastNextHour: forecast => assert.equal(forecast.minutes[0].precipitationIntensity, Math.fround(2.4)),
    };
    const flatbufferPath = product => `${appleWeather}?fixture=flatbuffer-all&dataSets=${product}&${weatherParameters}&API.ColorfulClouds.Token=fixture-only&AirQuality.Current.Index.Provider=ColorfulCloudsUS`;
    const flatbufferInput = Buffer.from(sdkFixture);
    const forecasts = 'currentWeather,forecastDaily,forecastHourly,forecastNextHour';
    await compare('WK3 FlatBuffer simultaneous forecast bytes', flatbufferPath(forecasts),
        response => forecastBytes(response, 3, forecasts.split(',')));
    const longForecast = hours => encodeWeather(WK3, {
        forecastHourly: { metadata: appleSourceMetadata, hours: Array(hours).fill(appleHour) },
    });
    assert.throws(() => longForecast(8193), RangeError);
    flatFixtures.set('long-hourly', longForecast(8192));
    await compare('WK3 FlatBuffer maximum hourly vector',
        flatbufferPath('forecastHourly').replace('flatbuffer-all', 'long-hourly'), response => {
            const hourly = binary(WK3)(response).forecastHourly();
            return [hourly.hoursLength(), hourly.hours(0).temperature(), response.body.length];
        });
    flatFixtures.delete('long-hourly');
    const appleForecasts = flatbufferPath(forecasts).replace('Weather.Provider=QWeather', 'Weather.Provider=WeatherKit');
    await compare('WK3 Apple-only forecasts preserve exact bytes',
        appleForecasts.replace('NextHour.Provider=QWeather', 'NextHour.Provider=WeatherKit'), ({ body }) => {
            assert.deepEqual(body, flatbufferInput);
            return body;
        });
    await compare('WK3 Apple forecasts with independent QWeather next hour', appleForecasts, (response, reference) => {
        const weather = decodeWk3Weather(response);
        qweatherForecasts.forecastNextHour(weather.forecastNextHour);
        return normalizeWeather(weather, reference);
    });
    const originalEvents = WK3.Codec.decode('Weather', WK3.Weather.getRootAsWeather(new ByteBuffer(flatbufferInput))).weatherEvents;
    assert.equal(originalEvents.events[0].summaryText, '合成降水事件');
    for (const [product, checkForecast] of Object.entries(qweatherForecasts)) {
        await compare(`WK3 FlatBuffer ${product} and preserved weatherEvents`, flatbufferPath(product), (response, reference) => {
            const weather = decodeWk3Weather(response);
            const forecast = weather[product];
            assert.deepEqual([forecast.metadata.latitude, forecast.metadata.longitude], [32.125, 119.5]);
            checkForecast(forecast);
            assert.deepEqual(weather.weatherEvents, originalEvents);
            return { weather: normalizeWeather(weather, reference), bytes: forecastBytes(response, 3, [product]) };
        });
    }
    qweatherFixtures['/v7/weather/10d'].updateTime = '2026-07-16T08:00+08:00';
    for (const [format, decode] of [['JSON', weatherJson], ['FlatBuffer', wk3Weather]]) {
        const path = format === 'JSON' ? `${appleWeather}?dataSets=forecastDaily&${weatherParameters}` : flatbufferPath('forecastDaily');
        await compare(`WK3 ${format} matches QWeather daily forecasts with UTC midnight and a non-UTC host clock`,
            path, (response, reference) => {
                const weather = decode(response, reference);
                assert.equal(weather.forecastDaily.days[0].temperatureMax, 30);
                assert.equal(weather.forecastDaily.metadata.reportedTime, forecastStart);
                return weather;
            });
    }
    delete qweatherFixtures['/v7/weather/10d'].updateTime;
    const caiyunPath = flatbufferPath('currentWeather,forecastDaily,forecastHourly').replace('Weather.Provider=QWeather', 'Weather.Provider=ColorfulClouds');
    const checkCaiyunForecast = (daily, hourly) => (response, reference) => {
        const weather = wk3Weather(response, reference);
        assert.equal(weather.currentWeather.temperature, 27);
        assert.equal(weather.forecastDaily.days[0].temperatureMax, daily);
        assert.equal(weather.forecastHourly.hours[0].temperature, hourly);
        return weather;
    };
    await compare('WK3 FlatBuffer preserves forecasts with fractional ColorfulClouds probabilities',
        caiyunPath, checkCaiyunForecast(24, 21));
    const originalForecast = structuredClone(caiyunForecast);
    for (const key of ['precipitation', 'precipitation_08h_20h', 'precipitation_20h_32h']) {
        caiyunForecast.daily[key][0].probability = 72;
    }
    caiyunForecast.hourly.precipitation[0].probability = 72;
    await compare('WK3 FlatBuffer accepts integer ColorfulClouds probabilities',
        caiyunPath, checkCaiyunForecast(30, 26));
    const wk2Path = (product, params, fixture = 'flatbuffer') =>
        `${appleWeather.replace('/v3/', '/v2/')}?fixture=${fixture}&dataSets=${product}&${params}`;
    const caiyunParams = 'country=CN&Weather.Provider=ColorfulClouds&Weather.Replace=CN&NextHour.Provider=ColorfulClouds&API.ColorfulClouds.Token=fixture-only';
    for (const [label, time] of [['fractional', forecastStart + 0.125], ['string', String(forecastStart)]]) {
        caiyunRealtime = structuredClone(caiyunAir);
        caiyunRealtime.result.server_time = time;
        await compare(`WK2 rejects ${label} ColorfulClouds time when backfilling current weather`,
            wk2Path('currentWeather', caiyunParams, 'wk2-precipitation'), ({ body }) => {
                assert.deepEqual(body, Buffer.from(flatFixtures.get('wk2-precipitation')));
                return body;
            });
        await compare(`WK3 preserves Apple current weather for ${label} ColorfulClouds time`,
            `${appleWeather}?fixture=flatbuffer&dataSets=currentWeather&${caiyunParams}`, ({ body }) => {
                assert.deepEqual(body, binaryFixtures[1]);
                return body;
            });
        await compare(`WK3 JSON keeps ${label} ColorfulClouds time`,
            `${appleWeather}?dataSets=currentWeather&${caiyunParams}`, (response, reference) => {
                const weather = weatherJson(response, reference);
                assert.equal(weather.currentWeather.metadata.reportedTime, time);
                return weather;
            });
    }
    caiyunRealtime = caiyunAir;
    for (const [version, sdk] of [[2, WK2], [3, WK3]]) {
        const path = (product, params = '') =>
            `${appleWeather.replace('/v3/', '/v' + version + '/')}?fixture=wk${version}-custom&dataSets=${product}&${params}`;
        const setFixture = bytes => flatFixtures.set(`wk${version}-custom`, bytes);
        // Keep the table readable but shorten the UUID vector after the SDK validates it.
        const bytes = encodeWeather(sdk, { weatherAlerts: {
            ...appleWarnings, alerts: [{ ...appleWarnings.alerts[0], id: '11111111-1111-1111-1111-111111111111' }],
        } });
        const original = sdk.Weather.getRootAsWeather(new ByteBuffer(bytes)).weatherAlerts();
        const idBytes = original.alerts(0).id().bytesArray();
        new DataView(bytes.buffer).setUint32(idBytes.byteOffset - 4, 15, true);
        setFixture(bytes);
        await compare(`WK${version} preserves invalid alert UUID while updating minutes`,
            path('weatherAlerts,forecastNextHour', weatherParameters), response => {
                const root = binary(sdk)(response);
                const offset = response.body.indexOf(bytes);
                assert.ok(offset >= 0);
                assert.equal(root.weatherAlerts().bb_pos, offset + original.bb_pos);
                assert.ok(root.forecastNextHour().minutesLength() > 0);
                return root.forecastNextHour().minutesLength();
            });
        for (const providerName of ['ColorfulClouds', 'ColofulClouds', '彩云天气']) {
            setFixture(encodeWeather(sdk, { weatherAlerts: { ...appleWarnings, metadata: { providerName } } }));
            await compare(`WK${version} QWeather Web logo for ${providerName}`,
                path('weatherAlerts', 'WeatherAlerts.Provider=QWeatherWeb'), fullWeather(version));
        }
        const airQuality = {
            metadata: { providerName: 'QWeather', providerLogo: 'https://weatherkit.apple.com/assets/v2/QWeather.png' },
            scale: 'EPA_NowCast.1', previousDayComparison: 'SAME',
            pollutants: [{ pollutantType: 'PM2_5', units: 'MICROGRAMS_PER_CUBIC_METER', amount: 25 }],
        };
        setFixture(encodeWeather(sdk, { airQuality }));
        await compare(`WK${version} refreshes only the air quality logo`, path('airQuality'), fullWeather(version));
        setFixture(encodeWeather(sdk, { airQuality: { ...airQuality, metadata: {}, pollutants: [] } }));
        await compare(`WK${version} uses pollutant provider logo when Apple metadata has no name`,
            path('airQuality', caiyunParams + '&AirQuality.Current.Index.Provider=Calculate'), fullWeather(version));
    }
    // Replay identical Apple products and provider failures through all three codecs.
    async function compareWithCalls(name, url, decode) {
        providerCalls = [];
        await compare(name, url, decode);
        const calls = official => providerCalls.filter(call => call.reference === official)
            .map(({ product, coordinates }) => JSON.stringify([product, coordinates])).sort();
        assert.deepEqual(calls(false), calls(true), name);
    }

    async function compareProducts(label, apple, datasets, params) {
        const path = `${appleWeather}?dataSets=${datasets}&${params}`;
        for (const [version, sdk] of [[2, WK2], [3, WK3]]) {
            flatFixtures.set('products', encodeWeather(sdk, apple));
            await compareWithCalls(`WK${version} ${label}`, path.replace('/v3/', '/v' + version + '/') + '&fixture=products', fullWeather(version));
        }
        jsonProducts = apple;
        await compareWithCalls(`WK3 JSON ${label}`, path + '&fixture=products-json', weatherJson);
    }

    const appleCurrent = { temperature: 20, metadata: { ...appleSourceMetadata, latitude: 30, longitude: 120 } };
    const locationAir = structuredClone(caiyunAir);
    locationAir.result.realtime.air_quality.obs_time = forecastStart;
    for (const serverTime of [undefined, null]) {
        caiyunRealtime = structuredClone(locationAir);
        caiyunRealtime.result.server_time = serverTime;
        await compareProducts(`ColorfulClouds current server_time ${serverTime}`,
            { currentWeather: appleCurrent }, 'currentWeather', caiyunParams);
    }
    for (const [label, location] of [
        ['absent', undefined], ['null', null], ['empty', []], ['partial', [31]],
        ['null member', [null, 118]], ['strings', ['31', '118']], ['zero', [0, 0]],
        ['outside bounds', [91, 181]], ['non-iterable', {}],
    ]) {
        caiyunRealtime = { ...locationAir, location };
        forecastLocation = location;
        await compareProducts(`ColorfulClouds ${label} location backfill`, {},
            'currentWeather,forecastNextHour', caiyunParams);
        await compareProducts(`ColorfulClouds ${label} location merge`, {
            currentWeather: appleCurrent,
            forecastDaily: { days: [{ forecastStart: dailyStart }, { forecastStart: dailyStart + 86400 }] },
            forecastHourly: { hours: [{ forecastStart: forecastStart + 3600 }, { forecastStart: forecastStart + 7200 }] },
        }, 'currentWeather,forecastDaily,forecastHourly', caiyunParams);
        await compareProducts(`ColorfulClouds ${label} air location`,
            { airQuality: { previousDayComparison: 'SAME' } }, 'airQuality',
            caiyunParams + '&AirQuality.Current.Index.Provider=ColorfulCloudsUS');
    }
    forecastLocation = caiyunAir.location;
    caiyunRealtime = caiyunAir;

    const originalNow = { ...qweatherNow };
    Object.assign(qweatherNow, { dew: '3.8℃', humidity: '80%', temp: '2.7e1 C' });
    await compareProducts('QWeather parseFloat and parseInt prefixes', {}, 'currentWeather', weatherParameters);
    Object.assign(qweatherNow, { ...originalNow, cloud: 1e-7, dew: [24] });
    await compareProducts('QWeather scientific notation and array values', {}, 'currentWeather', weatherParameters);
    Object.assign(qweatherNow, originalNow);

    const originalAqi = qweatherAir.indexes[0].aqi;
    qweatherAir.indexes[0].aqi = 45;
    const statusForecasts = {
        forecastDaily: { days: [{ forecastStart: dailyStart }, { forecastStart: dailyStart + 86400 }] },
        forecastHourly: { hours: [{ forecastStart: forecastStart + 3600 }, { forecastStart: forecastStart + 7200 }] },
    };
    for (const code of ['200', 200]) {
        for (const fixture of Object.values(qweatherFixtures)) fixture.code = code;
        await compareProducts(`QWeather ${typeof code} status`, statusForecasts,
            'currentWeather,forecastDaily,forecastHourly,forecastNextHour', weatherParameters);
    }
    for (const fixture of Object.values(qweatherFixtures)) delete fixture.code;

    const applePm = [{ pollutantType: 'PM2_5', units: 'MICROGRAMS_PER_CUBIC_METER', amount: 25 }];
    const appleIndex = { metadata: {}, scale: 'HJ6332012.1', pollutants: applePm, index: 120, categoryIndex: 4 };
    const airParams = weatherParameters + '&AirQuality.Current.Pollutants.Provider=QWeather&AirQuality.Current.Index.Provider=QWeather';
    for (const [label, response] of [
        ['absent indexes', { ...qweatherAir, indexes: undefined }],
        ['null indexes', { ...qweatherAir, indexes: null }],
        ['empty indexes', { ...qweatherAir, indexes: [] }],
        ['non-array indexes', { ...qweatherAir, indexes: {} }],
        ['null subIndexes', { ...qweatherAir, pollutants: [{ ...qweatherAir.pollutants[0], subIndexes: null }] }],
        ['invalid ppm', { ...qweatherAir, pollutants: [{ code: 'o3', concentration: { value: null, unit: 'ppm' } }] }],
        ['null index row', { ...qweatherAir, indexes: [null] }],
        ['missing concentration', { ...qweatherAir, pollutants: [{ code: 'pm2p5' }] }],
        ['null error', { ...qweatherAir, error: null }],
        ['missing pollutants', {}],
        ['missing AQI', { ...qweatherAir, indexes: [{ code: 'cn-mee' }] }],
        ['null AQI', { ...qweatherAir, indexes: [{ code: 'cn-mee', aqi: null }] }],
        ['level prefix', { ...qweatherAir, indexes: [{ code: 'cn-mee', aqi: 45, level: '2级' }] }],
        ['numeric tag', { ...qweatherAir, metadata: { tag: 1 } }],
        ['hex AQI', { ...qweatherAir, indexes: [{ code: 'cn-mee', aqi: '0x56' }] }],
        ['array AQI', { ...qweatherAir, indexes: [{ code: 'cn-mee', aqi: [56] }] }],
        ['string sub-index', { ...qweatherAir, pollutants: [
            { ...qweatherAir.pollutants[0], subIndexes: [{ code: 'cn-mee', aqi: '60' }] },
        ] }],
        ['unknown pollutant', { ...qweatherAir, pollutants: [
            { ...qweatherAir.pollutants[0], code: 'X', subIndexes: [{ code: 'cn-mee', aqi: 60 }] },
        ] }],
    ]) {
        qweatherAirResponse = response;
        for (const [stage, air] of [['index', appleIndex], ['pollutants', { metadata: {}, scale: 'EPA_NowCast.1' }]]) {
            await compareProducts(`QWeather ${label} during ${stage}`,
                { airQuality: { ...air, previousDayComparison: 'SAME' } }, 'airQuality,currentWeather', airParams);
        }
    }
    qweatherAirResponse = qweatherAir;

    for (const previousDayComparison of [0, '']) {
        jsonProducts = { airQuality: { ...appleIndex, previousDayComparison } };
        await compareWithCalls(`WK3 JSON preserves previousDayComparison ${JSON.stringify(previousDayComparison)}`,
            `${appleWeather}?fixture=products-json&dataSets=airQuality&${airParams}&AirQuality.Current.Index.Replace=None`, weatherJson);
    }

    for (const provider of ['ColorfulCloudsCN', 'ColorfulCloudsUS']) {
        for (const [label, retry] of [['failed', { status: 'failed' }], ['recovered', caiyunAir]]) {
            caiyunRealtime = [{ status: 'failed' }, retry];
            await compareProducts(`${provider} ${label} retry with Apple category`, { airQuality: appleIndex }, 'airQuality',
                `${caiyunParams}&AirQuality.Current.Index.Provider=${provider}&AirQuality.Comparison.Yesterday.IndexProvider=${provider}`);
        }
    }
    const caiyunIndexParams = caiyunParams + '&AirQuality.Current.Index.Provider=ColorfulCloudsUS';
    for (const [label, location] of [['absent', undefined], ['null', null], ['non-iterable', {}]]) {
        caiyunHistoryLocation = location;
        caiyunRealtime = [{ status: 'failed' }, caiyunAir];
        await compareProducts(`ColorfulClouds ${label} history location before retry`, { airQuality: appleIndex },
            'airQuality', caiyunIndexParams);
    }
    for (const status of ['error', undefined]) {
        caiyunHistoryHourly = { ...defaultHistoryHourly, status };
        caiyunHistoryLocation = null;
        caiyunRealtime = caiyunAir;
        await compareProducts(`ColorfulClouds history status ${status} with null location`,
            { airQuality: appleIndex }, 'airQuality', caiyunIndexParams);
        caiyunHistoryLocation = caiyunAir.location;
        caiyunRealtime = [{ status: 'failed' }, caiyunAir];
        await compareProducts(`ColorfulClouds history status ${status} before retry`,
            { airQuality: appleIndex }, 'airQuality', caiyunIndexParams);
    }
    caiyunRealtime = caiyunAir;
    for (const [label, hourly] of [
        ['missing air_quality', { status: 'ok' }],
        ['empty aqi', { status: 'ok', air_quality: { aqi: [] } }],
        ['missing value', historyHourly(undefined)],
        ['null value', historyHourly(null)],
    ]) {
        caiyunHistoryHourly = hourly;
        await compareProducts(`ColorfulClouds history with ${label}`,
            { airQuality: appleIndex }, 'airQuality,forecastNextHour', caiyunIndexParams);
    }
    caiyunRealtime = [{ status: 'failed' }, caiyunAir];
    for (const [label, hourly] of [
        ['null value', historyHourly(null)],
        ['missing US index', historyHourly({ chn: 20 })],
        ['negative US index', historyHourly({ usa: -1 })],
        ['null US index', historyHourly({ usa: null })],
        ['object keyed by zero', { status: 'ok', air_quality: { aqi: { 0: { value: { usa: 35 } } } } }],
    ]) {
        caiyunHistoryHourly = hourly;
        await compareProducts(`ColorfulClouds history with ${label} before retry`,
            { airQuality: appleIndex }, 'airQuality', caiyunIndexParams);
    }
    caiyunHistoryHourly = defaultHistoryHourly;
    for (const usa of ['?', '', false]) {
        caiyunRealtime = structuredClone(locationAir);
        caiyunRealtime.result.realtime.air_quality.aqi.usa = usa;
        await compareProducts(`ColorfulClouds raw AQI ${JSON.stringify(usa)}`,
            { airQuality: appleIndex }, 'airQuality', caiyunIndexParams);
    }
    caiyunRealtime = { status: 'failed' };
    const historyFallback = caiyunParams + '&API.QWeather.Token=fixture-only&AirQuality.Current.Index.Provider=ColorfulCloudsUS&AirQuality.Comparison.Yesterday.IndexProvider=Calculate';
    await compareProducts('QWeather comparison after failed current index', { airQuality: appleIndex }, 'airQuality', historyFallback);
    historyCode = 200;
    await compareProducts('QWeather numeric historical status', { airQuality: appleIndex }, 'airQuality', historyFallback);
    historyCode = '200';
    const originalHistory = history;
    for (const [label, row, algorithm] of [
        ['null PM2.5', { pm25: null }, 'EU_EAQI'],
        ['invalid PM2.5', { pm25: 'N/A' }, 'EU_EAQI'],
        ['mixed concentrations', { pm25: 44, pm10: null }, 'EU_EAQI'],
        ['empty hour', {}, 'EU_EAQI'],
        ['numeric prefix', { pm25: '45.2 ppm' }, 'EU_EAQI'],
        ['unscored CO', { co: null }, 'EU_EAQI'],
        ['scored CO', { co: null }, 'WAQI_InstantCast_CN'],
        ['invalid risk input', { pm25: 'N/A', pm10: '35' }, 'HK_AQHI'],
        ['invalid weighted input', { pm25: 'N/A', pm10: '35' }, 'AQHI_Multi_CN'],
        ['provider level', { level: '3级' }, 'None'],
    ]) {
        history = row;
        await compareProducts(`QWeather history ${label} after failed current index`, { airQuality: appleIndex },
            'airQuality,forecastNextHour', historyFallback + '&AirQuality.Calculate.Algorithm=' + algorithm);
    }
    history = originalHistory;
    caiyunRealtime = caiyunAir;
    for (const [provider, scale] of [['Calculate', 'EPA_NowCast.1'], ['ColorfulCloudsCN', 'HJ6332012.1']]) {
        const params = `${caiyunParams}&API.QWeather.Token=fixture-only&AirQuality.Current.Index.Replace=None&AirQuality.Comparison.Yesterday.IndexProvider=${provider}`;
        for (const categoryIndex of [0, '0', 'bad', '2', '', null, -1]) {
            jsonProducts = { airQuality: { ...appleIndex, scale, categoryIndex } };
            await compareWithCalls(`WK3 JSON ${provider} comparison with categoryIndex ${JSON.stringify(categoryIndex)}`,
                `${appleWeather}?fixture=products-json&dataSets=airQuality&${params}`, weatherJson);
        }
    }
    for (const [provider, index] of [['ColorfulClouds', 'QWeather'], ['QWeather', 'ColorfulCloudsUS']]) {
        const params = `${caiyunParams}&API.QWeather.Token=fixture-only&AirQuality.Current.Pollutants.Provider=${provider}`;
        caiyunRealtime = provider === 'ColorfulClouds' ? { status: 'failed' } : caiyunAir;
        qweatherAirResponse = provider === 'QWeather' ? { error: { code: '429' } } : qweatherAir;
        await compareProducts(`${provider} unavailable without Apple metadata`,
            { airQuality: { scale: 'HJ6332012.1', previousDayComparison: 'SAME' } },
            'airQuality', `${params}&AirQuality.Current.Index.Provider=${index}`);
        const failedIndex = provider === 'QWeather' ? provider : 'ColorfulCloudsUS';
        await compareProducts(`${provider} index unavailable with Apple pollutants`,
            { airQuality: { metadata: {}, scale: 'HJ6332012.1', previousDayComparison: 'SAME',
                pollutants: [{ pollutantType: 'PM2_5', units: 'MICROGRAMS_PER_CUBIC_METER', amount: 25 }] } },
            'airQuality', `${params}&AirQuality.Current.Index.Provider=${failedIndex}`);
        for (const providerName of [undefined, 'Apple', 'QWeather']) {
            for (const [scale, pollutants] of [['HJ6332012.1', []], ['EPA_NowCast.1', undefined]]) {
                const airQuality = { metadata: { providerName }, scale, pollutants, previousDayComparison: 'SAME' };
                await compareProducts(`${provider} unavailable, ${providerName ?? 'unnamed'} ${scale}`,
                    { airQuality }, 'airQuality', `${params}&AirQuality.Current.Index.Provider=${index}`);
            }
        }
    }
    qweatherAirResponse = qweatherAir;
    qweatherAir.indexes[0].aqi = originalAqi;
    caiyunRealtime = caiyunAir;

    const failedForecast = wk2Path('airQuality,forecastDaily', weatherParameters + '&API.ColorfulClouds.Token=fixture-only');
    providerCalls = [];
    await compare('WK2 air history continues after a forecast failure', failedForecast, fullWeather(2));
    for (const reference of [true, false]) {
        assert.equal(providerCalls.filter(call => call.reference === reference && call.product === 'hourly').length, 1);
    }
    for (const params of [weatherParameters, caiyunParams]) {
        const provider = new URLSearchParams(params).get('Weather.Provider');
        await compare('WK2 ' + provider + ' absent forecast roots', wk2Path('forecastDaily,forecastHourly', params),
            fullWeather(2));
        await compare('WK2 ' + provider + ' absent current weather vectors', wk2Path('currentWeather', params, 'wk2-precipitation'), fullWeather(2));
        for (const version of [2, 3]) {
            const path = wk2Path('currentWeather', params).replace('/v2/', '/v' + version + '/').replace('32.125/119.5', '32.1250/119.500');
            providerCalls = [];
            await compare('WK' + version + ' ' + provider + ' coordinate spelling', path, fullWeather(version));
            const expected = '119.5,32.125';
            assert.deepEqual(providerCalls.map(call => call.coordinates), [expected, expected]);
            if (provider === 'ColorfulClouds') assert.ok(providerCalls.every(call => call.referer === 'https://caiyunapp.com/'));
        }
    }
    for (const version of [2, 3]) {
        providerCalls = [];
        const path = wk2Path('currentWeather', caiyunParams).replace('/v2/', '/v' + version + '/').replace('32.125/119.5', '-0.00/0.0');
        await compare(`WK${version} zero coordinates`, path, fullWeather(version));
        assert.deepEqual(providerCalls.map(call => call.coordinates), ['0,0', '0,0']);
    }
    providerCalls = [];
    await compare('concurrent ColorfulClouds products fetch realtime independently',
        appleWeather + '?fixture=air-empty&dataSets=airQuality,currentWeather,weatherAlerts&WeatherAlerts.Provider=ColorfulClouds&' + caiyunParams,
        weatherJson);
    assert.equal(providerCalls.filter(call => call.product === 'realtime').length, 6);
    const wk3Formats = [['JSON', '', weatherJson], ['FlatBuffer', '&fixture=flatbuffer-all', wk3Weather]];
    const compareWk3 = async (label, product, params) => {
        for (const [format, fixture, decode] of wk3Formats) {
            const input = fixture || (product.includes('airQuality') ? '&fixture=air-empty' : '');
            await compare(`WK3 ${format} ${label}`, `${appleWeather}?dataSets=${product}&${params}${input}`, decode);
        }
    };
    await compare('WK2 keeps alert area, translations, news and location during an alert update',
        wk2Path('weatherAlerts', 'WeatherAlerts.Provider=QWeatherWeb', 'wk2-products'), (response, reference) => {
            const weather = fullWeather(2)(response, reference);
            const root = binary(WK2)(response);
            assert.equal(root.locationInfo().secondaryName(), '测试区');
            assert.equal(root.news().placements(0).articles(0).cta().url(), 'https://example.test/news');
            assert.match(weather.weatherAlerts.detailsUrl, /alertDetails/);
            assert.equal(weather.weatherAlerts.metadata.providerLogo, 'https://weatherkit.apple.com/assets/v2/QWeather.png');
            const alert = weather.weatherAlerts.alerts[0];
            assert.equal(alert.area, '测试区');
            assert.deepEqual(alert.eventTexts.map(row => row.message), ['暴雨', 'Rain']);
            return weather;
        });
    await compare('WK2 retains unreadable legacy alert bytes while adding minute weather',
        wk2Path('weatherAlerts,forecastNextHour', weatherParameters, 'wk2-legacy'), response => {
            const root = binary(WK2)(response);
            const original = legacy.asUint8Array();
            const offset = response.body.indexOf(original);
            assert.ok(offset >= 0);
            assert.equal(root.weatherAlerts().bb_pos, offset + WK2.Weather.getRootAsWeather(new ByteBuffer(original)).weatherAlerts().bb_pos);
            assert.ok(root.forecastNextHour().minutesLength() > 0);
            return root.forecastNextHour().minutesLength();
        });
    await compare('WK2 preserves an unreadable hourly forecast',
        wk2Path('forecastHourly', caiyunParams, 'wk2-nan'), ({ body }) => {
            assert.deepEqual(body, Buffer.from(flatFixtures.get('wk2-nan')));
            return body;
        });
    await compare('WK2 keeps snowfall intensity and amount distinct when merging an hour',
        wk2Path('forecastHourly', caiyunParams, 'wk2-precipitation'), (response, reference) => {
            const weather = fullWeather(2)(response, reference);
            const hour = weather.forecastHourly.hours[0];
            assert.deepEqual([hour.temperature, hour.snowfallIntensity, hour.snowfallAmount], [26, 1.25, 3.5]);
            return weather;
        });
    alertIssueTime = '2026-12-24T02:10Z';
    await compareWk3('QWeather web UTC minute alert list', 'weatherAlerts', 'WeatherAlerts.Provider=QWeatherWeb');
    alertIssueTime = compactIssueTime;
    for (const provider of ['QWeather', 'ColorfulClouds']) {
        await compareWk3(`${provider} alert summary defaults`, 'weatherAlerts',
            `${caiyunParams}&API.QWeather.Token=fixture-only&WeatherAlerts.Provider=${provider}`);
    }
    const firstDay = qweatherFixtures['/v7/weather/10d'].daily[0];
    const originalMoon = firstDay.moonPhase;
    for (const moon of [undefined, '未知']) {
        firstDay.moonPhase = moon;
        const label = `QWeather moonPhase=${moon} over FULL`;
        await compareWk3(label, 'forecastDaily', weatherParameters);
        await compare(`WK2 ${label}`, wk2Path('forecastDaily', weatherParameters, 'wk2-precipitation'), response => {
            const day = binary(WK2)(response).forecastDaily().days(0);
            return [day.temperatureMax(), day.moonPhase()];
        });
    }
    firstDay.moonPhase = originalMoon;

    const qMinutely = qweatherFixtures['/v7/minutely/5m'];
    const originalMinutes = qMinutely.minutely;
    for (const precip of ['0.1', null, '', undefined]) {
        qMinutely.minutely = [
            { fxTime: '2026-07-16T08:05:00+08:00', precip },
            { fxTime: '2026-07-16T08:10:00+08:00', precip: '1.0' },
        ];
        const label = `QWeather first five minutes precip=${JSON.stringify(precip)}`;
        await compareWk3(label, 'forecastNextHour', weatherParameters);
        await compare(`WK2 ${label}`, wk2Path('forecastNextHour', weatherParameters), fullWeather(2));
    }
    qMinutely.minutely = [];
    const originalRain = caiyunMinutely.precipitation_2h;
    caiyunMinutely.precipitation_2h = [];
    for (const [provider, params] of [['QWeather', weatherParameters], ['ColorfulClouds', caiyunParams]]) {
        const label = `${provider} empty minute samples`;
        await compareWk3(label, 'forecastNextHour', params);
        await compare(`WK2 ${label}`, wk2Path('forecastNextHour', params), response => {
            const forecast = binary(WK2)(response).forecastNextHour();
            return [forecast.forecastStart(), forecast.forecastEnd(), forecast.minutesLength(), forecast.summaryLength()];
        });
    }

    // The last sample closes the summary without contributing to its maximum.
    // Put distinct peaks on both sides of the summary and output cutoffs.
    async function checkMinuteLimits(provider, params, length, peak) {
        const label = `${provider} minute limits at ${length} samples`;
        const count = Math.min(length, 85);
        const start = provider === 'QWeather' ? forecastStart : forecastStart - 60;
        const first = provider === 'QWeather' ? start + 300 : start;
        const end = start + count * 60;
        const last = first + (count - 1) * 60;
        const checkWk3 = decode => (response, reference) => {
            const weather = decode(response, reference);
            const forecast = weather.forecastNextHour;
            assert.equal(forecast.forecastStart, start);
            assert.equal(forecast.forecastEnd, end);
            assert.equal(forecast.minutes.length, count);
            assert.equal(forecast.minutes.at(-1).startTime, last);
            assert.equal(forecast.summary[0].precipitationIntensity, peak);
            return weather;
        };
        for (const [format, fixture, decode] of wk3Formats) {
            await compare(`WK3 ${format} ${label}`, `${appleWeather}?dataSets=forecastNextHour&${params}${fixture}`, checkWk3(decode));
        }
        await compare(`WK2 ${label}`, wk2Path('forecastNextHour', params), response => {
            const forecast = binary(WK2)(response).forecastNextHour();
            assert.equal(forecast.forecastStart(), start);
            assert.equal(forecast.forecastEnd(), end);
            assert.equal(forecast.minutesLength(), count);
            assert.equal(forecast.minutes(count - 1).startTime(), last);
            assert.equal(forecast.summary(0).precipitationIntensity(), peak);
            return Array.from({ length: count }, (_, i) => forecast.minutes(i).precipitationIntensity());
        });
    }
    for (const slots of [14, 15, 16, 17, 18]) {
        qMinutely.minutely = Array.from({ length: slots }, (_, i) => ({
            fxTime: iso(forecastStart + (i + 1) * 300), precip: i < 14 ? '0.25' : '0.5',
        }));
        await checkMinuteLimits('QWeather', weatherParameters, slots * 5, 3);
    }
    for (const length of [70, 71, 72, 84, 85, 86]) {
        caiyunMinutely.precipitation_2h = Array(length).fill(1);
        caiyunMinutely.precipitation_2h[69] = 2;
        caiyunMinutely.precipitation_2h.fill(6, 70);
        await checkMinuteLimits('ColorfulClouds', caiyunParams, length, length === 70 ? 1 : 2);
    }
    qMinutely.minutely = originalMinutes;
    caiyunMinutely.precipitation_2h = originalRain;

    async function checkPeriods(label, params, count, tokens, expectedCondition, literal = false) {
        const product = 'forecastNextHour';
        const formats = [
            ['WK2', wk2Path(product, params), fullWeather(2)],
            ...wk3Formats.map(([name, fixture, decode]) =>
                ['WK3 ' + name, `${appleWeather}?dataSets=${product}&${params}${fixture}`, decode]),
        ];
        const checkForecast = decode => (response, reference) => {
            const forecast = decode(response, reference)[product];
            const conditions = forecast.condition ?? [];
            assert.equal(forecast.summary.length, count);
            assert.deepEqual(conditions.map(row => row.forecastToken), tokens);
            if (expectedCondition) {
                assert.equal(conditions[0].beginCondition, expectedCondition);
                assert.equal(conditions[0].endCondition, expectedCondition);
            }
            for (const rows of [forecast.summary, conditions]) {
                if (!rows.length) continue;
                assert.equal(rows.at(-1).endTime, undefined);
                for (let i = 1; i < rows.length; i++) assert.equal(rows[i - 1].endTime, rows[i].startTime);
            }
            return forecast;
        };
        const endpoint = params === weatherParameters ? '/v7/minutely/5m' : 'minutely';
        const products = reference => providerCalls.filter(call => call.reference === reference).map(call => call.product);
        for (const [format, path, decode] of formats) {
            providerCalls = [];
            await compare(`${literal ? 'default' : 'configured'} ${format} minute periods ${label}`, path, checkForecast(decode), { literal });
            assert.deepEqual(products(true), [endpoint]);
            assert.deepEqual(products(false), [endpoint]);
        }
    }
    for (const [pattern, tokens] of [
        ['C', ['CLEAR']], ['R', ['CONSTANT']],
        ['CR', ['START', 'CONSTANT']], ['RC', ['STOP', 'CLEAR']],
        ['CRC', ['START_STOP', 'STOP', 'CLEAR']], ['RCR', ['STOP_START', 'START', 'CONSTANT']],
        ['CRCR', ['START_STOP', 'STOP_START', 'START', 'CONSTANT']],
        ['RCRC', ['STOP_START', 'START_STOP', 'STOP', 'CLEAR']],
        ['CRCRC', []], ['RCRCRC', []],
    ]) {
        caiyunMinutely.precipitation_2h = [...pattern].flatMap(c => c === 'C' ? [0, 0] : [1, 1]);
        await checkPeriods(pattern, caiyunParams, pattern.length, tokens);
    }
    const originalDescription = caiyunMinutely.description;
    caiyunMinutely.description = '小雪';
    for (const [intensity, type] of [[1, 'FLURRIES'], [0.2, 'POSSIBLE_FLURRIES']]) {
        caiyunMinutely.precipitation_2h = Array(3).fill(intensity);
        await checkPeriods(type, caiyunParams, 1, ['CONSTANT'], type);
    }
    // Hono uses the server default even when the query requests QWeather.
    caiyunToken = database.WeatherKit.Settings.API.ColorfulClouds.Token;
    const honoParams = 'country=CN&NextHour.Provider=QWeather';
    await checkPeriods('POSSIBLE_FLURRIES', honoParams, 1, ['CONSTANT'], 'POSSIBLE_FLURRIES', true);
    caiyunMinutely.description = originalDescription;
    caiyunMinutely.precipitation_2h = [1, 1, 0, 0];
    await checkPeriods('RC', honoParams, 2, ['STOP', 'CLEAR'], undefined, true);
    caiyunToken = 'fixture-only';
    caiyunMinutely.precipitation_2h = originalRain;
    const originalSummary = qMinutely.summary;
    qMinutely.summary = '冰雹';
    for (const [precip, type] of [['0.2', 'HAIL'], ['0.01', 'POSSIBLE_HAIL']]) {
        qMinutely.minutely = [{ ...originalMinutes[0], precip }];
        await checkPeriods(type, weatherParameters, 1, ['CONSTANT'], type);
    }
    Object.assign(qMinutely, { summary: originalSummary, minutely: originalMinutes });

    overnight = midnightForecast();
    const caiyunEndpoint = '/v2.6/fixture-only/119.5,32.125/';
    for (const [provider, params, endpoints, apiError] of [
        ['QWeather', weatherParameters, {
            currentWeather: '/v7/weather/now', forecastDaily: '/v7/weather/10d',
            forecastHourly: '/v7/weather/168h', forecastNextHour: '/v7/minutely/5m',
        }, { code: '429' }],
        ['ColorfulClouds', caiyunParams, {
            currentWeather: caiyunEndpoint + 'realtime', forecastDaily: caiyunEndpoint + 'daily',
            forecastHourly: caiyunEndpoint + 'hourly', forecastNextHour: caiyunEndpoint + 'minutely',
        }, { status: 'failed' }],
    ]) {
        const path = `${appleWeather}?dataSets=${Object.keys(endpoints).join(',')}&${params}`;
        const scenarios = [{ label: 'all products available' }];
        for (const failed of Object.keys(endpoints)) {
            scenarios.push({ failed, label: `${failed} HTTP 503` }, { failed, label: `${failed} API error`, error: apiError });
        }
        for (const { failed, label, error } of scenarios) {
            overnight.outagePath = endpoints[failed];
            overnight.apiError = error;
            await compare(`WK3 JSON ${provider} across midnight, ${label}`, path, (response, reference) => {
                const weather = weatherJson(response, reference);
                if (failed) assert.deepEqual(weather[failed], midnightApple[failed]);
                if (failed !== 'currentWeather') assert.equal(weather.currentWeather.temperature, provider === 'QWeather' ? 26 : 27);
                if (failed !== 'forecastDaily') {
                    assert.deepEqual(weather.forecastDaily.days.map(day => day.temperatureMax), [30, 32]);
                    assert.equal(weather.forecastDaily.days[0].forecastEnd, midnight);
                }
                if (failed !== 'forecastHourly') {
                    assert.deepEqual(weather.forecastHourly.hours.map(hour => hour.temperature), [26, 23]);
                }
                if (failed !== 'forecastNextHour') {
                    const minutes = weather.forecastNextHour.minutes;
                    const index = provider === 'QWeather' ? 5 : 1;
                    assert.equal(minutes[index - 1].startTime, midnight - 60);
                    assert.equal(minutes[index].startTime, midnight);
                    assert.ok(minutes[index].precipitationIntensity > 0);
                }
                return weather;
            });
        }
    }
    overnight = undefined;

    for (const key of ['wind', 'precipitation.local']) {
        caiyunRealtime = structuredClone(caiyunAir);
        const current = caiyunRealtime.result.realtime;
        if (key === 'wind') delete current.wind;
        else delete current.precipitation.local;
        await compare(`WK2 preserves current weather for missing ColorfulClouds ${key}`,
            wk2Path('currentWeather', caiyunParams), fullWeather(2));
        for (const [format, fixture, decode] of wk3Formats) {
            await compare(`WK3 ${format} preserves only current weather for missing ColorfulClouds ${key}`,
                `${appleWeather}?dataSets=currentWeather,forecastHourly&${caiyunParams}${fixture}`, decode);
        }
    }
    caiyunRealtime = caiyunAir;
    const probability = caiyunMinutely.probability;
    delete caiyunMinutely.probability;
    await compare('WK2 skips ColorfulClouds minutes without probabilities',
        wk2Path('forecastNextHour', caiyunParams), response => binary(WK2)(response).forecastNextHour()?.minutesLength());
    for (const [format, fixture, decode] of wk3Formats) {
        await compare(`WK3 ${format} skips ColorfulClouds minutes without probabilities`,
            `${appleWeather}?dataSets=forecastNextHour&${caiyunParams}${fixture}`, decode);
    }
    caiyunMinutely.probability = probability;
    const intensities = caiyunMinutely.precipitation_2h;
    // The final minute closes the period without updating its maximum.
    for (const [chances, length] of [
        [[], 120], [[0.8], 120], [[0.8, 0.34], 120], [[0.8, 0.34, 0.09], 120],
        [[0.8], 31], [[0.8], 32], [[0, null, 0.4], 85],
    ]) {
        caiyunMinutely.probability = chances;
        caiyunMinutely.precipitation_2h = Array(length).fill(1);
        const label = `ColorfulClouds probabilities ${JSON.stringify(chances)} for ${length} minutes`;
        await compare(`WK2 ${label}`, wk2Path('forecastNextHour', caiyunParams), fullWeather(2));
        for (const [format, fixture, decode] of wk3Formats) {
            await compare(`WK3 ${format} ${label}`, `${appleWeather}?dataSets=forecastNextHour&${caiyunParams}${fixture}`, decode);
        }
    }
    Object.assign(caiyunMinutely, { probability, precipitation_2h: intensities });
    const precipitationRows = ['precipitation', 'precipitation_08h_20h', 'precipitation_20h_32h']
        .map(key => caiyunForecast.daily[key][0]);
    const hourRain = caiyunForecast.hourly.precipitation[0];
    const savedRain = { ...hourRain };
    for (const [chance, amount] of [[undefined, 2], [72, undefined], [null, null], [0, 0], [72, '2'], ['72', 2]]) {
        for (const row of [...precipitationRows, hourRain]) row.probability = chance;
        hourRain.value = amount;
        const label = `ColorfulClouds chance=${JSON.stringify(chance)}, amount=${JSON.stringify(amount)} over existing Apple values`;
        const products = 'forecastDaily,forecastHourly';
        await compare(`WK2 ${label}`, wk2Path(products, caiyunParams, 'wk2-precipitation'), fullWeather(2));
        for (const [format, fixture, decode] of wk3Formats) {
            await compare(`WK3 ${format} ${label}`, `${appleWeather}?dataSets=${products}&${caiyunParams}${fixture}`, decode);
        }
    }
    for (const row of precipitationRows) row.probability = 72;
    Object.assign(hourRain, savedRain);
    const qweatherHour = qweatherFixtures['/v7/weather/168h'].hourly[0];
    const dew = qweatherNow.dew;
    qweatherNow.dew = '';
    delete qweatherHour.dew;
    await compare('WK2 preserves current weather for an empty QWeather dew point',
        wk2Path('currentWeather', weatherParameters), response => {
            const current = binary(WK2)(response).currentWeather();
            return [current.temperature(), current.temperatureDewPoint()];
        });
    for (const [format, fixture, decode] of wk3Formats) {
        await compare(`WK3 ${format} QWeather blank current and missing hourly dew points`,
            `${appleWeather}?dataSets=currentWeather,forecastHourly,forecastDaily&${weatherParameters}${fixture}`, decode);
    }
    qweatherNow.dew = qweatherHour.dew = dew;
    const visibility = qweatherNow.vis;
    qweatherNow.vis = null;
    for (const [format, fixture, decode] of wk3Formats) {
        await compare(`WK3 ${format} QWeather null visibility`,
            `${appleWeather}?dataSets=currentWeather&${weatherParameters}${fixture}`, decode);
    }
    qweatherNow.vis = visibility;
    for (const key of ['humidity', 'visibility', 'wind', 'temperature']) {
        const saved = caiyunForecast.daily[key];
        delete caiyunForecast.daily[key];
        for (const [format, fixture, decode] of wk3Formats) {
            await compare(`WK3 ${format} ColorfulClouds missing daily ${key}`,
                `${appleWeather}?dataSets=forecastDaily,forecastHourly&${caiyunParams}${fixture}`, decode);
        }
        caiyunForecast.daily[key] = saved;
    }
    const hourly = caiyunForecast.hourly;
    const temperature = hourly.temperature[0].value;
    delete hourly.temperature[0].value;
    for (const [format, fixture, decode] of wk3Formats) {
        await compare(`WK3 ${format} ColorfulClouds hourly temperature row without a value`,
            `${appleWeather}?dataSets=forecastHourly&${caiyunParams}${fixture}`, decode);
    }
    hourly.temperature[0].value = temperature;
    const apparent = hourly.apparent_temperature;
    delete hourly.apparent_temperature;
    await compare('WK3 JSON preserves the hourly product when ColorfulClouds omits a required array',
        caiyunPath.replace('fixture=flatbuffer-all&', ''), (response, reference) => {
            const weather = weatherJson(response, reference);
            assert.equal(weather.forecastHourly.metadata.providerName, 'Apple');
            assert.equal(weather.forecastHourly.hours[0].temperature, 21);
            return weather;
        });
    hourly.apparent_temperature = apparent;
    for (const [key, rows] of Object.entries(hourly)) {
        if (Array.isArray(rows) && key !== 'wind') rows.push({ ...rows[0] });
    }
    hourly.skycon[1].datetime = '2026-07-16T10:00:00+08:00';
    await compare('WK3 FlatBuffer preserves the whole hourly product when ColorfulClouds wind data ends early',
        caiyunPath, checkCaiyunForecast(30, 21));
    Object.assign(caiyunForecast, originalForecast);
    for (const product of ['weatherAlerts', 'airQuality']) {
        await compare(`WK3 FlatBuffer ${product}`,
            flatbufferPath(product), wk3Weather);
    }
    const qweatherIndex = 'AirQuality.Current.Index.Provider=QWeather&AirQuality.Current.Pollutants.Provider=QWeather&API.QWeather.Token=fixture-only';
    const wk2AirPath = wk2Path('airQuality', 'country=CN&' + qweatherIndex, 'wk2-products');
    const wk3AirPath = `${appleWeather}?country=CN&fixture=flatbuffer-all&dataSets=airQuality&${qweatherIndex}`;
    const checkIndex = (sdk, expected) => response => {
        const index = binary(sdk)(response).airQuality()?.index();
        assert.equal(index, expected);
        return index;
    };
    const unchangedWk2 = ({ body }) => {
        assert.deepEqual(body, binaryFixtures[0]);
        return body;
    };
    const fractionalIndex = qweatherAir.indexes[0].aqi;
    qweatherAir.indexes[0].aqi = 45;
    await compare('WK2 writes integer QWeather AQI with Apple metadata', wk2AirPath, checkIndex(WK2, 45));
    await compare('WK3 FlatBuffer writes integer QWeather AQI', wk3AirPath, checkIndex(WK3, 45));
    const matchedUnits = `${qweatherIndex}&AirQuality.Current.Pollutants.Units.Replace=HJ6332012`;
    await compareWk3('matched QWeather unit scale with current weather', 'airQuality,currentWeather',
        `${caiyunParams}&${matchedUnits}`);
    await compare('WK2 matched QWeather unit scale', wk2Path('airQuality', matchedUnits), fullWeather(2));
    await compareWk3('unmatched QWeather unit scale', 'airQuality',
        `${qweatherIndex}&AirQuality.Current.Pollutants.Units.Replace=EU.EAQI`);
    for (const provider of ['QWeather', 'ColorfulClouds']) {
        const params = `${caiyunParams}&API.QWeather.Token=fixture-only&AirQuality.Current.Pollutants.Provider=${provider}`
            + '&AirQuality.Current.Index.Provider=Calculate&AirQuality.Calculate.Algorithm=EU_EAQI'
            + '&AirQuality.Current.Pollutants.Units.Replace=EU.EAQI';
        for (const mode of ['Scale', 'Force_US_ppb']) {
            await compareWk3(`${provider} calculated sub-indexes with ${mode}`, 'airQuality',
                `${params}&AirQuality.Current.Pollutants.Units.Mode=${mode}`);
        }
    }
    qweatherAir.indexes[0].aqi = fractionalIndex;
    await compare('WK2 FlatBuffer preserves the body for fractional QWeather AQI', wk2AirPath, ({ body }) => {
        assert.deepEqual(body, Buffer.from(wk2Products));
        return body;
    });
    await compare('WK3 FlatBuffer preserves the body when a fractional QWeather index cannot be encoded',
        wk3AirPath, ({ body }) => {
            assert.deepEqual(body, flatbufferInput);
            return body;
        });
    const pollutantKeys = ['pm25', 'pm10', 'o3', 'no2', 'so2', 'co'];
    for (const [label, keys, value] of [
        ['absent', ['pm25'], undefined], ['one null', ['pm25'], null],
        ['only CO', pollutantKeys.slice(0, -1), undefined], ['all absent', pollutantKeys, undefined],
        ['all null', pollutantKeys, null], ['negative', pollutantKeys, -1], ['zero', pollutantKeys, 0],
    ]) {
        caiyunRealtime = structuredClone(caiyunAir);
        const air = caiyunRealtime.result.realtime.air_quality;
        air.obs_time = forecastStart;
        for (const key of keys) air[key] = value;
        for (const provider of ['Calculate', 'ColorfulCloudsUS', 'ColorfulCloudsCN']) {
            const params = `${caiyunParams}&AirQuality.Current.Index.Provider=${provider}&AirQuality.Calculate.Algorithm=EU_EAQI`;
            const name = `ColorfulClouds ${label} concentrations with ${provider}`;
            await compare(`WK2 ${name}`, wk2Path('airQuality', params), fullWeather(2));
            for (const [format, fixture, decode] of wk3Formats) {
                await compare(`WK3 ${format} ${name}`,
                    `${appleWeather}?dataSets=airQuality&${params}${fixture || '&fixture=air-empty'}`, decode);
            }
        }
    }
    caiyunRealtime = caiyunAir;
    for (const algorithm of [
        'UBA', 'EU_EAQI', 'WAQI_InstantCast_US', 'WAQI_InstantCast_CN', 'WAQI_InstantCast_CN_25_DRAFT',
        'CA_AQHI', 'HK_AQHI', 'CN_DEATH_AQHI', 'CN_DEATH_HK_AQHI', 'AQHI_Multi_CN', 'AQHI_Multi_CN_HK',
    ]) {
        const path = `${appleWeather}?dataSets=airQuality&fixture=air-empty&${caiyunParams}&AirQuality.Current.Index.Provider=Calculate&AirQuality.Calculate.Algorithm=${algorithm}`;
        await compare(`WK3 JSON ColorfulClouds pollutant sub-indexes for ${algorithm}`, path, weatherJson);
    }
    const airComparison = appleWeather + '?fixture=air-empty&dataSets=airQuality&' + caiyunParams +
        '&API.QWeather.Token=fixture-only&AirQuality.Comparison.ReplaceWhenCurrentChange=true';
    for (const pollutants of ['WeatherKit', 'ColorfulClouds', 'QWeather']) {
        for (const index of ['WeatherKit', 'Calculate', 'QWeather', 'ColorfulCloudsUS', 'ColorfulCloudsCN', 'WAQI']) {
            for (const yesterday of ['QWeather', 'ColorfulCloudsUS', 'ColorfulCloudsCN', 'Calculate']) {
                const path = airComparison + '&AirQuality.Current.Pollutants.Provider=' + pollutants +
                    '&AirQuality.Current.Index.Provider=' + index + '&AirQuality.Comparison.Yesterday.IndexProvider=' + yesterday;
                await compare(['WK3 comparison', pollutants, index, yesterday].join(' '), path, weatherJson);
            }
        }
    }
    const historyParams = 'AirQuality.Current.Index.Provider=Calculate&AirQuality.Comparison.Yesterday.IndexProvider=';
    const historyPath = airComparison + '&' + historyParams;
    if (referenceWorker) {
        // Use a fresh instance, then keep the same server and Worker store for the retries.
        const gridPath = historyPath + 'Calculate&API.WAQI.Token=grid-fixture';
        for (const [label, data, count] of [
            ['invalid grid', 'invalid', 1],
            ['retry after invalid grid', grid, 1],
            ['warm grid cache', 'invalid', 0],
        ]) {
            gridBody = data;
            await compare('WK3 QWeather history with ' + label, gridPath, weatherJson);
            const fetches = requests.filter(call => call.reference && call.host === 'raw.githubusercontent.com');
            assert.equal(fetches.length, count, label);
        }
        gridBody = '{}';
        const emptyGridPath = historyPath + 'Calculate&API.WAQI.Token=empty-grid-fixture';
        await compare('WK3 QWeather history with an empty grid object', emptyGridPath, weatherJson);
        gridBody = grid;
        await compare('WK3 QWeather history after an empty grid object', emptyGridPath, weatherJson);
    }
    await compare('WK2 missing QWeather comparison callback', wk2Path('airQuality', caiyunParams +
        '&API.QWeather.Token=fixture-only&AirQuality.Comparison.ReplaceWhenCurrentChange=true&' + historyParams + 'QWeather'),
        fullWeather(2));
    history.pm2p5 = history.pm25;
    delete history.pm25;
    await compare('historical v7 ignores pm2p5', historyPath + 'Calculate', weatherJson);
    history = undefined;
    await compare('unavailable QWeather history preserves current data', historyPath + 'QWeather', weatherJson);
    const airParameters = 'country=CN&dataSets=airQuality&fixture=air-empty&API.ColorfulClouds.Token=fixture-only&AirQuality.Current.Index.Provider=ColorfulCloudsUS';
    await compare('WK3 JSON air quality with ColorfulClouds', `${appleWeather}?${airParameters}`, weatherJson);
    await compare('WK3 JSON calculated air quality using supplemented pollutants',
        `${appleWeather}?${airParameters.replace('ColorfulCloudsUS', 'Calculate')}&AirQuality.Calculate.Algorithm=EU_EAQI`, weatherJson);
    await compare('WK3 JSON QWeather pollutant conversion, primary fallback and index',
        `${appleWeather}?${airParameters.replace('ColorfulCloudsUS', 'QWeather')}&AirQuality.Current.Pollutants.Provider=QWeather&API.QWeather.Token=fixture-only`, weatherJson);
    await compare('WK3 JSON QWeather optional primary below index 50',
        `${appleWeather}?${airParameters.replace('ColorfulCloudsUS', 'QWeather')}&AirQuality.Current.Pollutants.Provider=QWeather&AirQuality.Current.Index.ForceCNPrimaryPollutants=false&API.QWeather.Token=fixture-only`, weatherJson);
    await compare('WK3 JSON WAQI index with configured token',
        `${appleWeather}?${airParameters.replace('ColorfulCloudsUS', 'WAQI')}&API.WAQI.Token=fixture-only`, weatherJson);
    await compare('WK3 JSON WAQI index using nearest station',
        `${appleWeather}?${airParameters.replace('ColorfulCloudsUS', 'WAQI')}`, weatherJson);
    await compare('WK3 JSON ColorfulClouds previous-day comparison',
        `${appleWeather}?${airParameters}&AirQuality.Comparison.ReplaceWhenCurrentChange=true`, weatherJson);
    caiyunHistoryUnavailable = true;
    await compare('WK3 JSON AQI replacement when yesterday data is unavailable',
        `${appleWeather}?${airParameters}&AirQuality.Comparison.ReplaceWhenCurrentChange=true`, weatherJson);
    caiyunRealtime = structuredClone(caiyunAir);
    const realtime = caiyunRealtime.result.realtime;
    delete realtime.air_quality.description;
    await compare('WK3 JSON ColorfulClouds AQI with no description',
        `${appleWeather}?${airParameters}`, (response, reference) => {
            const weather = weatherJson(response, reference);
            assert.equal(weather.airQuality.index, 87);
            return weather;
        });
    const observationTime = realtime.air_quality.obs_time;
    realtime.air_quality.aqi.usa = 87.6;
    const fractionalAir = airParameters.replace('air-empty', 'flatbuffer');
    const wk2FractionalAir = `${appleWeather.replace('/v3/', '/v2/')}?${fractionalAir}`;
    realtime.air_quality.aqi.usa = 87;
    await compare('WK2 preserves the body for a ColorfulClouds timestamp string', wk2FractionalAir, unchangedWk2);
    realtime.air_quality.obs_time = forecastStart;
    await compare('WK2 writes integer ColorfulClouds AQI and a numeric timestamp', wk2FractionalAir, (response, reference) => {
        const weather = fullWeather(2)(response, reference);
        const air = weather.airQuality;
        assert.equal(air.index, 87);
        assert.equal(air.metadata.reportedTime, forecastStart);
        const co = air.pollutants.find(p => p.pollutantType === 'CO');
        assert.equal(co.units, 'MICROGRAMS_PER_CUBIC_METER');
        assert.equal(co.amount, 500);
        return weather;
    });
    realtime.air_quality.aqi.usa = 87.6;
    await compare('WK2 preserves the body for fractional ColorfulClouds AQI', wk2FractionalAir, unchangedWk2);
    await compare('WK3 FlatBuffer preserves the body for fractional ColorfulClouds AQI',
        `${appleWeather}?${fractionalAir}`, ({ body }) => {
            assert.deepEqual(body, binaryFixtures[1]);
            return body;
        });
    await compare('WK3 JSON keeps fractional ColorfulClouds AQI',
        `${appleWeather}?${airParameters}`, (response, reference) => {
            const weather = weatherJson(response, reference);
            assert.equal(weather.airQuality.index, 87.6);
            return weather;
        });
    realtime.air_quality.obs_time = observationTime;
    const calculatedAir = airParameters.replace('ColorfulCloudsUS', 'Calculate') + '&AirQuality.Calculate.Algorithm=EU_EAQI';
    realtime.air_quality.aqi = { usa: null };
    await compare('WK3 JSON calculated AQI from ColorfulClouds concentrations without a provider AQI',
        `${appleWeather}?${calculatedAir}`, (response, reference) => {
            const weather = weatherJson(response, reference);
            assert.match(weather.airQuality.scale, /^EU\.EAQI/);
            assert.ok(weather.airQuality.index > 0);
            assert.ok(weather.airQuality.pollutants.some(pollutant => pollutant.pollutantType === 'PM2_5' && pollutant.amount === 30));
            return weather;
        });
    await compare('WK3 FlatBuffer calculates AQI from ColorfulClouds concentrations without a provider AQI',
        `${appleWeather}?${calculatedAir.replace('air-empty', 'flatbuffer-all')}`, (response, reference) => {
            const weather = wk3Weather(response, reference);
            assert.match(weather.airQuality.scale, /^EU\.EAQI/);
            assert.ok(weather.airQuality.index > 0);
            return weather;
        });
    await compare('WK3 JSON backfill keeps the ColorfulClouds observation timestamp string',
        `${appleWeather}?${calculatedAir.replace('&fixture=air-empty', '')}`, (response, reference) => {
            const weather = weatherJson(response, reference);
            assert.equal(weather.airQuality.metadata.reportedTime, observationTime);
            assert.ok(weather.airQuality.index > 0);
            return weather;
        });
    const flatbufferCalculatedAir = calculatedAir.replace('air-empty', 'flatbuffer');
    await compare('WK3 FlatBuffer preserves the body for a ColorfulClouds timestamp string',
        `${appleWeather}?${flatbufferCalculatedAir}`, ({ body }) => {
            assert.deepEqual(body, binaryFixtures[1]);
            return body;
        });
    realtime.air_quality.obs_time = forecastStart;
    await compare('WK3 FlatBuffer backfills air quality with a numeric ColorfulClouds timestamp',
        `${appleWeather}?${flatbufferCalculatedAir}`, (response, reference) => {
            const weather = wk3Weather(response, reference);
            assert.equal(weather.airQuality.metadata.reportedTime, forecastStart);
            assert.ok(weather.airQuality.index > 0);
            return weather;
        });
    for (const [name, airQuality] of [
        ['no air-quality data', undefined],
        ['no AQI or concentrations', { aqi: {} }],
        ['an explicitly unsupported location', { ...caiyunAir.result.realtime.air_quality, description: { usa: '' } }],
    ]) {
        realtime.air_quality = airQuality;
        await compare(`WK3 JSON preserves Apple AQ when ColorfulClouds reports ${name}`,
            `${appleWeather}?${calculatedAir}`, (response, reference) => {
                const weather = weatherJson(response, reference);
                assert.deepEqual(weather.airQuality, {
                    metadata: appleSourceMetadata, pollutants: [], previousDayComparison: 'UNCHANGED', scale: 'EPA_NowCast.1',
                });
                return weather;
            });
    }
    if (referenceWorker) console.log('WIRE', totals);
    process.exitCode = mismatches ? 1 : 0;
} finally {
    await referenceWorker?.dispose();
    await Promise.all(children.map(async child => {
        if (child.exitCode !== null || child.signalCode !== null) return;
        const closed = once(child, 'close');
        if (child.spawnfile === 'cargo') process.kill(-child.pid, 'SIGTERM');
        else child.kill('SIGTERM');
        await closed;
    }));
    fixture.close();
    await rm(runDir, { recursive: true });
}
