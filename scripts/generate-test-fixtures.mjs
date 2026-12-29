import { writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

if (process.argv.length !== 3) {
    throw new Error('Usage: node scripts/generate-test-fixtures.mjs /path/to/official-NSRingo-WeatherKit-checkout');
}
const reference = resolve(process.argv[2]);
const require = createRequire(resolve(reference, 'package.json'));
const { Builder } = require('flatbuffers');
const { WK2, WK3 } = await import(pathToFileURL(require.resolve('@nsringo/weatherkit')));
const fixture = (name, builder) => writeFile(new URL(`../tests/fixtures/${name}`, import.meta.url), builder.asUint8Array());

const start = Date.parse('2026-07-16T00:00:00Z') / 1000;
const metadata = { providerName: 'Fixture Apple', latitude: 32.125, longitude: 119.5 };
const wk3 = new Builder(1024);
wk3.finish(WK3.Codec.encode('Weather', wk3, {
    currentWeather: { metadata, temperature: 11, conditionCode: ['CLEAR'] },
    forecastDaily: { metadata, days: [{ forecastStart: start, temperatureMax: 17 }] },
    forecastHourly: { metadata, hours: [{ forecastStart: start, temperature: 15 }] },
}));
await fixture('wk3-weather.synthetic.bin', wk3);

const wk2 = new Builder(1024);
const name = wk2.createString(metadata.providerName);
WK2.Metadata.startMetadata(wk2);
WK2.Metadata.addProviderName(wk2, name);
WK2.Metadata.addLatitude(wk2, metadata.latitude);
WK2.Metadata.addLongitude(wk2, metadata.longitude);
const oldMetadata = WK2.Metadata.endMetadata(wk2);
WK2.CurrentWeatherData.startCurrentWeatherData(wk2);
WK2.CurrentWeatherData.addMetadata(wk2, oldMetadata);
WK2.CurrentWeatherData.addTemperature(wk2, 11);
const current = WK2.CurrentWeatherData.endCurrentWeatherData(wk2);
WK2.Weather.startWeather(wk2);
WK2.Weather.addCurrentWeather(wk2, current);
wk2.finish(WK2.Weather.endWeather(wk2));
await fixture('wk2-weather.synthetic.bin', wk2);
