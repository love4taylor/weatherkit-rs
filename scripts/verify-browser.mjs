import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';

const [origin, dependencies, decoderPath, mode = 'module'] = process.argv.slice(2);
const upstreamVersion = 'v4.0.1';
assert.ok(['module', 'hono'].includes(mode));
const require = createRequire(resolve(dependencies, 'package.json'));
const { launch } = require('puppeteer');
const { PNG } = require('pngjs');
const decode = require(resolve(decoderPath));
const browser = await launch({ headless: true, args: ['--no-sandbox', '--disable-dev-shm-usage'] });

try {
    const context = browser.defaultBrowserContext();
    await context.setPermission(origin,
        { permission: { name: 'clipboard-read' }, state: 'granted' },
        { permission: { name: 'clipboard-write', allowWithoutSanitization: false }, state: 'granted' },
    );
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    const navigate = async path => {
        const response = await page.goto(origin + path, { waitUntil: 'networkidle0' });
        assert.equal(response.status(), 200);
        assert.match(response.headers()['content-security-policy'], /default-src 'none'/);
    };
    const visible = selector => page.waitForSelector(selector, { visible: true });
    const assertMastheadAtTop = async () => {
        assert.equal(await page.$eval('.masthead', element => element.getBoundingClientRect().top), 0);
    };
    await navigate('/');
    await visible('#overview');
    await assertMastheadAtTop();
    assert.equal(new URL(page.url()).hash, '');
    assert.equal(await page.$eval('.release-link', link => link.href),
        `https://github.com/NSRingo/WeatherKit/releases/tag/${upstreamVersion}`);
    assert.equal(await page.$eval('.release-link strong', version => version.textContent), upstreamVersion);
    await page.click('.page-navigation [data-view-link="install"]');
    await visible('#install');
    await page.goBack();
    await visible('#overview');
    assert.equal(new URL(page.url()).hash, '');
    await assertMastheadAtTop();
    await page.goto('about:blank');
    await navigate('/#overview');
    await visible('#overview');
    await assertMastheadAtTop();
    await navigate('/?client=surge#install');
    await visible('#client-surge');
    await assertMastheadAtTop();
    const surge = await page.$eval('#module-surge', element => element.value);
    await page.click('#client-surge button[data-copy]');
    await page.waitForFunction(() => document.querySelector('#copy-status-surge').textContent !== '', { timeout: 5000 });
    assert.match(await page.$eval('#copy-status-surge', element => element.textContent), /已复制/);
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), surge);
    await navigate('/?setting=calculation#defaults');
    await visible('#setting-calculation');
    await assertMastheadAtTop();
    if (mode === 'module') {
        await page.click('[data-view-link="docs"]');
        await visible('#docs');
        assert.equal(new URL(page.url()).searchParams.has('setting'), false);
        await page.goBack();
        await visible('#setting-calculation');
    } else {
        assert.equal(await page.$('[data-view-link="docs"], #docs'), null);
    }
    await navigate('/#docs');
    await visible(mode === 'module' ? '#docs' : '#overview');
    if (mode === 'hono') await page.waitForFunction(() => location.hash === '#overview');
    await assertMastheadAtTop();

    await page.setViewport({ width: 375, height: 740, isMobile: true, hasTouch: true });
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await navigate('/');
    await visible('#overview');
    assert.equal(new URL(page.url()).hash, '');
    await assertMastheadAtTop();
    await navigate('/?setting=calculation&client=surge#install');
    await visible('#client-surge');
    assert.equal(new URL(page.url()).searchParams.has('setting'), false);
    assert.ok(await page.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches));
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.focus('#choose-surge');
    await page.keyboard.press('End');
    await visible('#client-stash');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'choose-stash');
    assert.equal(new URL(page.url()).searchParams.get('client'), 'stash');

    const clients = { shadowrocket: 'srmodule', loon: 'lpx', surge: 'sgmodule', egern: 'yaml', stash: 'stoverride' };
    const markdown = await (await fetch(origin + '/index.md')).text();
    const llms = await (await fetch(origin + '/llms.txt')).text();
    assert.match(llms, /^# WeatherKit/);
    assert.ok(llms.includes(origin + '/index.md'));
    for (const text of [markdown, llms]) assert.ok(text.includes(`上游稳定版本：${upstreamVersion}。`));
    const home = await page.content();
    const notice = await page.$eval('.overview-disclaimer', element => element.textContent.trim());
    assert.match(notice, /^服务端日志脱敏已(开启|关闭)/);
    for (const text of [markdown, llms]) assert.ok(text.includes(notice));
    assert.ok(await page.$eval('#install .view-heading', element => element.textContent.includes('服务端日志脱敏')));
    assert.doesNotMatch(home + markdown + llms, /@@[\w.]+@@|fixture-private-token/);
    for (const text of [home, markdown, llms]) {
        assert.ok(text.includes('#defaults'));
        if (mode === 'hono') assert.doesNotMatch(text, /#docs|使用文档|参数|API\.QWeather\.Token/);
        else assert.match(text, /#docs/);
    }
    for (const [name, extension] of Object.entries(clients)) {
        const module = origin + '/modules/WeatherKit.' + extension;
        const input = suffix => page.$eval('#' + suffix + '-' + name, element => element.value);
        assert.equal(await input('module'), module);
        const install = new URL(await input('protocol'));
        assert.equal(install.protocol, name + ':');
        const target = install.searchParams.get('url') ?? install.searchParams.get('module') ?? install.searchParams.get('plugin');
        assert.equal(target, module);
        const moduleResponse = await fetch(module);
        assert.equal(moduleResponse.status, 200);
        assert.equal(moduleResponse.headers.get('x-content-type-options'), 'nosniff');
        const definition = await moduleResponse.text();
        assert.ok(definition.includes(origin + '/api/'));
        assert.ok(definition.split('\n').slice(0, 10).join('\n').includes(notice));
        assert.doesNotMatch(definition, /@@[\w.]+@@/);
        if (mode === 'hono' || name === 'stash') {
            assert.doesNotMatch(definition, /#!arguments|\[Argument\]|compat_arguments|DataSets|\.Provider|\.Token|\.Algorithm|\.Host/);
        } else {
            assert.match(definition, /#!arguments|\[Argument\]|compat_arguments/);
            assert.match(definition, /DataSets=/);
            assert.match(definition, /API\.QWeather\.Host\s*[:=]\s*(?:input,)?"?api\.qweather\.com\b/);
        }
        assert.ok(markdown.includes(module));
        assert.ok(llms.includes(module));

        const src = await page.$eval(`#client-${name} .qr-method img`, element => element.getAttribute('src'));
        assert.match(src, /^data:image\/png;base64,/);
        const response = await fetch(src);
        assert.equal(response.headers.get('content-type'), 'image/png');
        const png = PNG.sync.read(Buffer.from(await response.arrayBuffer()));
        const result = decode(new Uint8ClampedArray(png.data), png.width, png.height);
        const qr = new URL(result.data);
        assert.equal(qr.href, install.href, name + ' QR target');
    }
    const ico = await (await fetch(origin + '/favicon.ico')).arrayBuffer();
    assert.ok(new DataView(ico).getUint16(4, true) > 1);
    assert.equal((await fetch(origin + '/modules/', { redirect: 'manual' })).headers.get('location'), '/#install');
    assert.equal((await fetch(origin + '/modules/unknown')).status, 404);
    assert.deepEqual(errors, []);
    console.log('Chromium verified ' + mode + ' navigation, deep links, clipboard, history, mobile keyboard and all five module / QR pairs');
} finally {
    await browser.close();
}
