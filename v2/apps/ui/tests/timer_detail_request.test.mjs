import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import test from 'node:test';

const source = await readFile(new URL('../src/request.js', import.meta.url), 'utf8');
const execute = new (Object.getPrototypeOf(async () => {}).constructor)('dioxus', 'fetch', source);
const path = '/api/v2/timers/00000000-0000-4000-8000-000000000001';
const channel = (method, target) => ({recv: async () => ({
    method, path: target, body: null, csrf: 'synthetic-csrf', bootstrap: '',
})});

test('timer editing reads one current detail with the existing owner session', async () => {
    const result = await execute(channel('GET', path), async (target, options) => {
        assert.equal(target, path);
        assert.equal(options.method, 'GET');
        assert.equal(options.credentials, 'same-origin');
        assert.equal(options.body, undefined);
        assert.equal(options.headers.Authorization, undefined);
        assert.equal(options.headers['x-orkestr-csrf'], undefined);
        return Response.json({revision: 4, instruction: 'Current synthetic instruction.'});
    });
    assert.equal(result.status, 200);
    assert.equal(result.body.revision, 4);
});

test('timer detail reads do not admit mutations, foreign URLs or unscoped paths', async () => {
    for (const [method, target] of [
        ['POST', path], ['PUT', path], ['DELETE', path], ['GET', '/api/v2/timers'],
        ['GET', path + '?owner=other'], ['GET', path + '/schedule'],
        ['GET', '/api/v2/timers/not-a-uuid'], ['GET', 'https://example.invalid' + path],
        ['GET', path + '/../calendar'],
    ]) {
        await assert.rejects(
            execute(channel(method, target), () => assert.fail('fetch must not run')),
            /Invalid API path/,
            method + ' ' + target,
        );
    }
});
