// Refresh vendor snapshots and provider logos from an upstream checkout.
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

if (!process.argv[2]) throw new Error('Usage: node scripts/import-baseline.mjs /path/to/upstream');
const reference = resolve(process.argv[2]);
const vendor = new URL('../vendor/weatherkit/', import.meta.url);
const logos = new URL('../vendor/weatherkit/icons/', import.meta.url);
const from = path => pathToFileURL(resolve(reference, path)).href;
const load = path => import(from(path));
const files = new Map();
const saveJson = (path, data) => files.set(new URL(path, vendor), JSON.stringify(data, null, 2) + '\n');

const schemaPackage = 'node_modules/@nsringo/weatherkit';
const rootPackage = 'node_modules/@nsnanocat/flatbuffer-root';
const lock = JSON.parse(await readFile(resolve(reference, 'package-lock.json'), 'utf8'));
for (const path of [schemaPackage, rootPackage]) {
    const version = lock.packages?.[path]?.version;
    if (!version) throw new Error(`Missing locked version for ${path} in package-lock.json`);
    const pkg = JSON.parse(await readFile(resolve(reference, path, 'package.json'), 'utf8'));
    if (pkg.version !== version) {
        throw new Error(`Installed ${path} is ${pkg.version}, expected ${version} from package-lock.json`);
    }
}

const { default: database } = await load('src/function/database.mjs');
const settings = database.WeatherKit.Settings;
for (const provider of Object.values(settings.API)) provider.Token = null;
// The public QWeather host in the upstream snapshot has been retired.
settings.API.QWeather.Host = 'api.qweather.com';
saveJson('defaults.json', settings);

const scaleSource = await readFile(resolve(reference, 'src/class/AirQualityScale.mjs'), 'utf8');
const aliases = [...scaleSource.matchAll(/^\s+(?:"([a-z-]+)"|([a-z]+)): "(en-US|zh-Han[st]-[A-Z]+)",$/gm)];
const { default: Scale } = await load('src/class/AirQualityScale.mjs');
const scale = new Scale();
saveJson('scales.json', Object.fromEntries(['HK.AQHI', 'CN.AQHI'].map(which => [
    which,
    Object.fromEntries(aliases.map(([, quoted, bare]) => quoted ?? bare)
        .map(language => [language, JSON.parse(scale.Build(language, which).body)])),
])));

const { default: AirQuality } = await load('src/class/AirQuality.mjs');
saveJson('air-quality.json', AirQuality.Config);
const { WK2, WK3 } = await load(`${schemaPackage}/dist/index.js`);
saveJson('wk2-schema.json', WK2.Schema);
saveJson('wk3-schema.json', WK3.Schema);

const weatherSource = await readFile(resolve(reference, 'src/class/Weather.mjs'), 'utf8');
const { default: Weather } = await load('src/class/Weather.mjs');
const conditions = Object.fromEntries(
    [...weatherSource.split('static ConvertMoonPhase')[0].matchAll(/case "([^"]+)":/g)]
        .map(([, code]) => [code, Weather.ConvertWeatherCode(code)]).filter(([, value]) => value),
);
const moons = Object.fromEntries(
    [...weatherSource.split('static ConvertMoonPhase')[1].matchAll(/case "([^"]+)":/g)]
        .map(([, code]) => [code, Weather.ConvertMoonPhase(code)]).filter(([, value]) => value),
);
const availability = {};
const alerts = {};
for (const name of ['ColorfulClouds', 'QWeather']) {
    const providerSource = await readFile(resolve(reference, `src/class/${name}.mjs`), 'utf8');
    const section = providerSource.split('Availability: {')[1];
    availability[name] = Object.fromEntries(['Minutely', 'AirQuality'].map(product => [
        product, [...section.split(product + ': [')[1].split(']')[0].matchAll(/"([A-Z]+)"/g)].map(([, region]) => region),
    ]));
    if (name === 'ColorfulClouds') {
        alerts.caiyunEvents = Object.fromEntries(
            [...providerSource.split('Events: {')[1].split('}')[0].matchAll(/"?([0-9]+)"?: "([^"]+)"/g)]
                .map(([, code, event]) => [code, event]),
        );
    } else {
        const section = providerSource.split('EventCategories: [')[1].split('\n            ],')[0];
        alerts.qweatherCategories = [...section.matchAll(/category: "([^"]+)"\s*,\s*codes: \[([\s\S]*?)\n\s*\],/g)]
            .map(([, category, ranges]) => [category, [...ranges.matchAll(/\[(\d+),\s*(\d+)\]/g)]
                .map(([, start, end]) => [Number(start), Number(end)])]);
        if (!alerts.qweatherCategories.length) throw new Error('No alert categories imported');
    }
}
saveJson('provider-maps.json', { conditions, moons, availability, alerts });

const versions = ['v2', 'v3'];
for (const version of versions) {
    for (const provider of ['ColorfulClouds', 'WAQI', 'WeatherOL']) {
        const path = `${version}/${provider}.png`;
        files.set(new URL(path, logos), await readFile(resolve(reference, 'images/icon', path)));
    }
}
for (const version of versions) await mkdir(new URL(`${version}/`, logos), { recursive: true });
for (const [path, content] of files) await writeFile(path, content);
