import assert from 'node:assert/strict';
import test from 'node:test';
import { publishedUiBuild, validBuild } from '../src/ui_build_probe.mjs';

const ROOT_BUILD = '0123456789abcdef-abcdef0123456789';
const RELEASE_BUILD = 'a'.repeat(64);
const type = 'text/html; charset=utf-8';
const probe = (body, status, headers) => publishedUiBuild(async (path, options) => {
    assert.equal(path, '/');
    assert.equal(options.cache, 'no-store');
    assert.equal(options.redirect, 'error');
    return new Response(body, { status, headers });
});

test('reads the build from the selected bootstrap header or HTML head', async () => {
    assert.ok(validBuild(ROOT_BUILD));
    assert.equal(await probe('', 200, { 'content-type': type, 'x-orkestr-ui-build': ROOT_BUILD }), ROOT_BUILD);
    const meta = `<head><meta name="orkestr-ui-build" content="${RELEASE_BUILD}"></head>`;
    assert.equal(await probe(meta, 200, { 'content-type': type }), RELEASE_BUILD);
    assert.equal(await probe('x'.repeat(4096) + meta, 200, { 'content-type': type }), null);
});

test('ignores failures, non-HTML responses and invalid build IDs', async () => {
    const headers = { 'content-type': type, 'x-orkestr-ui-build': RELEASE_BUILD };
    for (const status of [204, 304, 401, 404, 503]) {
        assert.equal(await probe(null, status, headers), null);
    }
    assert.equal(await probe('{}', 200, { ...headers, 'content-type': 'application/json' }), null);
    assert.equal(await probe('', 200, { ...headers, 'x-orkestr-ui-build': 'invalid' }), null);
    assert.equal(await publishedUiBuild(async () => { throw Error('offline'); }), null);
});
