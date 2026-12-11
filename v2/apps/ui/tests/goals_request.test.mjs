import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import test from 'node:test';

const source = await readFile(new URL('../src/request.js', import.meta.url), 'utf8');
const execute = new (Object.getPrototypeOf(async () => {}).constructor)('dioxus', 'fetch', source);
const sidebar = '/api/v2/sidebar?include_hidden=true&include_goals=true';
const threads = '/api/v2/task-center/threads';
const goals = '/api/v2/task-center/goals';
const id = '00000000-0000-4000-8000-000000000001';
const request = (method, path) => ({recv: async () => ({
    method, path, body: method === 'GET' ? null : {}, csrf: 'synthetic-csrf', bootstrap: '',
})});

test('sidebar previews and the Goals tab reach the same-origin API', async () => {
    const paths = [
        ['GET', sidebar], ['GET', '/api/v2/sidebar?include_hidden=true'],
        ['GET', `${threads}?cursor=page%2B50%26fixture`],
        ['GET', `${threads}?goals=all&search=`],
        ['GET', `${threads}?goals=decision_needed&search=sample%20thread&cursor=next%2Bpage&limit=50`],
        ['GET', `${threads}?without_goals=true`], ['GET', `${threads}?goals=with_goals`],
        ['GET', `${threads}?goals=no_goal_yet`],
        ['GET', `${goals}?conversation=${id}`], ['POST', `${goals}?conversation=${id}`],
        ['PUT', `${goals}/${id}`],
        ['GET', `${goals}/${id}/history`], ['GET', `${goals}/${id}/history?before=42`],
    ];
    for (const [method, path] of paths) {
        await execute(request(method, path), async (actual, options) => {
            assert.equal(actual, path);
            assert.equal(options.credentials, 'same-origin');
            assert.equal(options.headers.Authorization, undefined);
            assert.equal(options.headers['x-orkestr-csrf'], method === 'GET' ? undefined : 'synthetic-csrf');
            return Response.json({ok: true});
        });
    }
});

test('goal requests reject unsupported query fields, paths and methods before fetch', async () => {
    for (const [method, path] of [
        ['PUT', sidebar], ['GET', `${sidebar}&include_goals=true`],
        ['GET', `${threads}?goals=unknown`], ['GET', `${threads}?goals=all&`],
        ['GET', `${threads}?goals=all&search=sample&owner=other`],
        ['POST', `${threads}?goals=all`],
        ['GET', `${goals}?conversation=${id}&foreign=1`], ['PUT', `${goals}/not-a-goal`],
        ['POST', `${goals}/${id}`], ['PUT', `${goals}/${id}/history`],
        ['GET', `${goals}/${id}/history?before=0`],
    ]) {
        await assert.rejects(execute(request(method, path), () => assert.fail('fetch must not run')), /Invalid API path/, path);
    }
});
