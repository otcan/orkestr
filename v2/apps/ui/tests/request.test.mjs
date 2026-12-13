import {readFile} from 'node:fs/promises';
import test from 'node:test';
import assert from 'node:assert/strict';
import './goals_request.test.mjs';
const code = await readFile(new URL('../src/request.js', import.meta.url), 'utf8');
const AsyncFunction = Object.getPrototypeOf(async function() {}).constructor;
const execute = new AsyncFunction('dioxus', 'fetch', code);
const base = {method:'POST',path:'/api/v2/browser/session',body:{username:'synthetic-user',password:'synthetic-password'},csrf:'',bootstrap:''};

test('local account setup uses a fixed same-origin path and preflight header without a bootstrap token', async () => {
    const path = '/api/v2/oss-setup/account';
    for (const method of ['GET', 'POST']) {
        await execute({recv:async()=>({...base,method,path,body:method==='GET'?null:base.body})},async(actual,options)=>{
            assert.equal(actual,path);
            assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-local-setup'],'1');
            assert.equal(options.headers['x-orkestr-bootstrap'],undefined);
            assert.equal(options.headers.Authorization,undefined);
            return Response.json({setup_required:true});
        });
    }
    for (const [method, rejected] of [['DELETE',path],['POST',path+'/..'],['GET',path+'?token=synthetic'],['POST','/api/v2/oss-setup/configure']]) {
        await assert.rejects(execute({recv:async()=>({...base,method,path:rejected})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('owner security APIs retain same-origin cookie and CSRF boundaries', async () => {
    for (const [method,path] of [['GET','/api/v2/browser/security'],['POST','/api/v2/browser/password'],['GET','/api/v2/browser/service-credentials'],['POST','/api/v2/browser/service-credentials'],['DELETE','/api/v2/browser/service-credentials/00000000-0000-4000-8000-000000000001'],['GET','/api/v2/browser/devices'],['DELETE','/api/v2/browser/devices/00000000-0000-4000-8000-000000000002']]) {
        await execute({recv:async()=>({...base,method,path,csrf:'synthetic-csrf',body:method==='POST'?{}:null})},async(actual,options)=>{
            assert.equal(actual,path);
            assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers.Authorization,undefined);
            assert.equal(options.headers['x-orkestr-csrf'],method==='GET'?undefined:'synthetic-csrf');
            return Response.json({ok:true});
        });
    }
    for (const path of ['/api/v2/machine/service-session','/api/v2/browser/security?redirect=https://example.invalid','/api/v2/browser/password/extra','/api/v2/browser/service-credentials/../password','/api/v2/browser/service-credentials/%2e%2e','//example.invalid/api/v2/browser/password','/api/v2/browser/devices/not-a-device','/api/v2/browser/devices/../session','/api/v2/browser/devices/00000000-0000-4000-8000-000000000002/extra','/api/v2/browser/devices?all=true']) {
        await assert.rejects(execute({recv:async()=>({...base,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('provider handoff and receipt keep scoped cookie paths and mutation CSRF', async () => {
    const root='/api/v2/conversations/00000000-0000-4000-8000-000000000001/provider-handoffs';
    for(const [method,path] of [['POST',root],['GET',root+'/synthetic:handoff']]) {
        await execute({recv:async()=>({...base,method,path,csrf:'synthetic-csrf',body:method==='POST'?{request_key:'synthetic:handoff'}:null})},async(actual,options)=>{
            assert.equal(actual,path);assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-csrf'],method==='POST'?'synthetic-csrf':undefined);
            assert.equal(options.headers.Authorization,undefined);return Response.json({ok:true});
        });
    }
    for(const path of [root+'/..',root+'/%2e%2e',root+'/synthetic?foreign=1'])
        await assert.rejects(execute({recv:async()=>({...base,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('chat model reads and the Fast model change keep fixed conversation paths and CSRF', async () => {
    const root='/api/v2/conversations/00000000-0000-4000-8000-000000000001';
    for(const [method,path] of [['GET',root+'/settings'],['GET',root+'/settings?include_default_model=true'],['GET',root+'/fast/settings'],['PUT',root+'/fast/settings'],['GET',root+'/execution'],['GET',root+'/intelligence']]) {
        await execute({recv:async()=>({...base,method,path,csrf:'synthetic-csrf',body:method==='PUT'?{expected_revision:0,model:'synthetic-model',reasoning_effort:'low'}:null})},async(actual,options)=>{
            assert.equal(actual,path);assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-csrf'],method==='PUT'?'synthetic-csrf':undefined);
            assert.equal(options.headers.Authorization,undefined);return Response.json({ok:true});
        });
    }
    for(const path of [root+'/fast/settings/..',root+'/fast/%2e%2e',root+'/fast/stop',root+'/settings?include_default_model=true&extra=1',root+'/execution?run_id=synthetic',root+'/fast/execution','/api/v2/conversations/not-a-uuid/fast/settings'])
        await assert.rejects(execute({recv:async()=>({...base,method:'GET',path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    for(const path of [root+'/intelligence',root+'/settings?include_default_model=true'])
        await assert.rejects(execute({recv:async()=>({...base,method:'PUT',path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('provider sign-in uses fixed paths with CSRF on every action', async () => {
    const root='/api/v2/provider-sign-in';
    const allowed=[['GET',root],...['codex','claude'].flatMap(p=>['start','code','cancel','sign-out'].map(a=>['POST',`${root}/${p}/${a}`]))];
    for(const [method,path] of allowed) {
        await execute({recv:async()=>({...base,method,path,csrf:'synthetic-csrf',body:method==='POST'?{}:null})},async(actual,options)=>{
            assert.equal(actual,path);assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-csrf'],method==='POST'?'synthetic-csrf':undefined);
            assert.equal(options.headers.Authorization,undefined);return Response.json({ok:true});
        });
    }
    for(const [method,path] of [['POST',root],['GET',root+'/codex/start'],['POST',root+'/openai/start'],['POST',root+'/codex/../start'],
        ['POST',root+'/codex/start?next=https://example.invalid'],['DELETE',root+'/codex/sign-out']])
        await assert.rejects(execute({recv:async()=>({...base,method,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('login credentials use JSON and same-origin cookies without caching', async () => {
    const input = {...base,bootstrap:'synthetic-bootstrap'};
    const result = await execute({recv:async()=>input},async(path, options)=>{
        assert.equal(path,'/api/v2/browser/session');
        assert.equal(options.credentials,'same-origin');
        assert.equal(options.cache,'no-store');
        assert.equal(options.headers['x-orkestr-bootstrap'],'synthetic-bootstrap');
        assert.equal(options.headers.Authorization,undefined);
        assert.deepEqual(JSON.parse(options.body),input.body);
        assert.ok(options.signal instanceof AbortSignal);
        return new Response('{"csrf_token":"synthetic-csrf","global_conversation_id":"synthetic-scope"}',{status:200});
    });
    assert.equal(result.body.csrf_token,'synthetic-csrf');
    assert.equal(result.body.token,undefined);
});

test('authenticated GET uses cookies without CSRF or Authorization headers',async()=>{
    await execute({recv:async()=>({...base,method:'GET',path:'/api/v2/projects',body:null,csrf:'synthetic-csrf'})},async(path,options)=>{
        assert.equal(path.includes('synthetic-session'),false);
        assert.equal(options.headers.Authorization,undefined);
        assert.equal(options.headers['x-orkestr-csrf'],undefined);
        assert.equal(options.body,undefined);
        assert.equal(options.headers['x-orkestr-bootstrap'],undefined);
        return new Response('{"projects":[],"next_cursor":null}');
    });
});

test('non-API URLs fail before fetch',async()=>{
    for(const path of ['https://example.invalid/api/v2/browser/session','//example.invalid/api/v2/browser/session','/api/v1/session','/api/v2/../../session','/api/v2/%2e%2e/session','/api/v2/browser/session#token','/api/v2/unknown','/api/v2/projects?token=synthetic']) {
        await assert.rejects(execute({recv:async()=>({...base,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('HTTP expiry survives malformed body without reflecting server markup',async()=>{
    const result = await execute({recv:async()=>base},async()=>new Response('<html>synthetic-error</html>',{status:401}));
    assert.deepEqual(result,{status:401,body:{code:'invalid_response',message:'Unexpected server response'}});
});

test('oversized response cancels reader before accumulating the entire body',async()=>{
    let cancelled = false;
    const response = new Response(new ReadableStream({
        start(controller) { controller.enqueue(new Uint8Array(8*1024*1024+1)); },
        cancel() { cancelled = true; }
    }));
    await assert.rejects(execute({recv:async()=>base},async()=>response),/Response exceeds client limit/);
    assert.equal(cancelled,true);
});

test('JSON split across UTF-8 chunks decodes correctly',async()=>{
    const bytes = new TextEncoder().encode('{"text":"日本語"}');
    const response = new Response(new ReadableStream({
        start(controller) { for(const byte of bytes) controller.enqueue(Uint8Array.of(byte)); controller.close(); }
    }));
    assert.deepEqual((await execute({recv:async()=>base},async()=>response)).body,{text:'日本語'});
});
test('canonical snapshot pagination remains a relative API request',async()=>{
    const path = '/api/v2/conversations/00000000-0000-4000-8000-000000000003?after=7&limit=100';
    const result = await execute({recv:async()=>({...base,method:'GET',path,body:null})},async(actual)=>{
        assert.equal(actual,path);
        return new Response('{"messages":[]}');
    });
    assert.deepEqual(result.body,{messages:[]});
});


test('a chat opens with only its newest snapshot page',async()=>{
    const conversation = '/api/v2/conversations/00000000-0000-4000-8000-000000000003';
    for (const path of [`${conversation}?before=9223372036854775807&limit=100`, `${conversation}?before=42&limit=100`]) {
        const result = await execute({recv:async()=>({...base,method:'GET',path,body:null})},async(actual)=>{
            assert.equal(actual,path);
            return new Response('{"messages":[]}');
        });
        assert.deepEqual(result.body,{messages:[]});
    }
    for (const path of [`${conversation}?before=0&limit=100`, `${conversation}?before=-1&limit=100`, `${conversation}?before=1&limit=50`,
        `${conversation}?before=1&after=1&limit=100`, `${conversation}?before=12345678901234567890&limit=100`, `${conversation}/messages?before=1&limit=100x`]) {
        await assert.rejects(execute({recv:async()=>({...base,method:'GET',path,body:null})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('cookie writes carry CSRF header without Authorization or token URLs',async()=>{
    await execute({recv:async()=>({...base,path:'/api/v2/projects',csrf:'synthetic-csrf'})},async(path,options)=>{
        assert.equal(path,'/api/v2/projects');
        assert.equal(options.headers['x-orkestr-csrf'],'synthetic-csrf');
        assert.equal(options.headers.Authorization,undefined);
        assert.equal(options.credentials,'same-origin');
        return new Response('{}');
    });
});

test('session resume and logout handle HttpOnly cookie authority and empty 204',async()=>{
    await execute({recv:async()=>({...base,method:'GET',body:null})},async(path,options)=>{
        assert.equal(path,'/api/v2/browser/session');
        assert.equal(options.headers['x-orkestr-csrf'],undefined);
        assert.equal(options.credentials,'same-origin');
        return new Response('{"csrf_token":"synthetic-csrf","global_conversation_id":"synthetic-scope"}');
    });
    const result = await execute({recv:async()=>({...base,method:'DELETE',body:null,csrf:'synthetic-csrf'})},async(path,options)=>{
        assert.equal(path,'/api/v2/browser/session');
        assert.equal(options.headers['x-orkestr-csrf'],'synthetic-csrf');
        assert.equal(options.headers.Authorization,undefined);
        return new Response(null,{status:204});
    });
    assert.deepEqual(result,{status:204,body:null});
});

test('browser bridge rejects both machine login routes before fetch',async()=>{
    for (const path of ['/api/v2/session','/api/v2/machine/session']) {
        await assert.rejects(execute({recv:async()=>({...base,path})},()=>assert.fail('machine login must not run')),/Invalid API path/);
    }
});

test('legacy bearer input cannot add Authorization or forge browser-managed headers',async()=>{
    await execute({recv:async()=>({...base,token:'synthetic-legacy-token',headers:{Authorization:'Bearer synthetic',Origin:'https://example.invalid',Cookie:'synthetic'}})},async(_,options)=>{
        for (const header of ['Authorization','Origin','Host','Cookie']) assert.equal(options.headers[header],undefined);
        assert.equal(options.credentials,'same-origin');
        return new Response('{}');
    });
});

test('rejected or uncertain logout cannot become a successful bridge result',async()=>{
    const input = {...base,method:'DELETE',body:null,csrf:'synthetic-stale-csrf'};
    const result = await execute({recv:async()=>input},async()=>new Response('{"code":"csrf_rejected","message":"Rejected"}',{status:403}));
    assert.equal(result.status,403);
    assert.equal(result.body.code,'csrf_rejected');
    await assert.rejects(execute({recv:async()=>input},async()=>{throw new Error('synthetic connection lost');}),/connection lost/);
});

test('sidebar, read marks and linked V1 history are the only new paths',async()=>{
    for(const path of ['/api/v2/sidebar','/api/v2/sidebar?include_hidden=true','/api/v2/sidebar/read','/api/v2/v1-threads/worker-synthetic-1/messages','/api/v2/v1-threads/synthetic/messages?before=12','/api/v2/v1-links/thr_AAAAAAAAAAAAAAAAAAAAAQ?instance=ins_AAAAAAAAAAAAAAAAAAAAAA','/api/v2/whatsapp-chats']) {
        await execute({recv:async()=>({...base,method:'GET',path,body:null})},async(seen)=>{assert.equal(seen,path);return new Response('{}');});
    }
    for(const path of ['/api/v2/v1-threads/../messages','/api/v2/v1-threads/a/b/messages','/api/v2/v1-threads/a%2Fb/messages','/api/v2/v1-threads/a/messages?before=-1','/api/v2/sidebar?x=1','/api/v2/sidebar?include_hidden=1','/api/v2/sidebar/other','/api/v2/v1-links/thr_short?instance=ins_AAAAAAAAAAAAAAAAAAAAAA','/api/v2/v1-links/thr_AAAAAAAAAAAAAAAAAAAAAQ','/api/v2/v1-links/../x','/api/v2/whatsapp-chats/x','/api/v2/whatsapp-chats?x=1']) {
        await assert.rejects(execute({recv:async()=>({...base,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('a message revision is an exact allowed path',async()=>{
    const conversation='/api/v2/conversations/00000000-0000-4000-8000-00000000000a';
    const path=`${conversation}/messages/00000000-0000-4000-8000-000000000101/revisions`;
    for(const method of ['POST','GET']) {
        await execute({recv:async()=>({...base,method,path,body:method==='POST'?{}:null,csrf:'synthetic-csrf'})},async(seen)=>{assert.equal(seen,path);return new Response('{}');});
    }
    for(const bad of [`${conversation}/messages/not-a-uuid/revisions`,`${path}/extra`,`${path}?limit=1`,`${conversation}/messages/../revisions`]) {
        await assert.rejects(execute({recv:async()=>({...base,path:bad})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('message attachments and V1 uploads are allowed paths',async()=>{
    for(const path of ['/api/v2/conversations/00000000-0000-4000-8000-00000000000a/message-attachments','/api/v2/v1-threads/synthetic-group/uploads']) {
        await execute({recv:async()=>({...base,method:'POST',path,body:{},csrf:'synthetic-csrf'})},async(seen,options)=>{assert.equal(seen,path);assert.equal(options.headers['x-orkestr-csrf'],'synthetic-csrf');return new Response('{}');});
    }
    for(const path of ['/api/v2/v1-threads/../uploads','/api/v2/conversations/x/message-attachments','/api/v2/v1-threads/a/uploads?x=1']) {
        await assert.rejects(execute({recv:async()=>({...base,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('conversation posts are read with one fixed page and never written from the browser bridge path list',async()=>{
    const path='/api/v2/conversations/00000000-0000-4000-8000-00000000000a/posts?limit=50';
    await execute({recv:async()=>({...base,method:'GET',path,body:null})},async(seen)=>{assert.equal(seen,path);return new Response('{}');});
    for(const bad of ['/api/v2/conversations/00000000-0000-4000-8000-00000000000a/posts','/api/v2/conversations/00000000-0000-4000-8000-00000000000a/posts?limit=51','/api/v2/conversations/00000000-0000-4000-8000-00000000000a/posts?pending=true&limit=50','/api/v2/conversations/x/posts?limit=50']) {
        await assert.rejects(execute({recv:async()=>({...base,path:bad})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('the chat folder is read with GET only, one encoded path value',async()=>{
    const conversation='/api/v2/conversations/00000000-0000-4000-8000-00000000000a';
    for(const path of [`${conversation}/workspace?path=`,`${conversation}/workspace?path=docs%2Fplan.md`,`${conversation}/workspace/preview?path=na%C3%AFve%20x.txt`]) {
        await execute({recv:async()=>({...base,method:'GET',path,body:null})},async(seen)=>{assert.equal(seen,path);return new Response('{}');});
    }
    for(const [method,bad] of [['POST',`${conversation}/workspace?path=a`],['DELETE',`${conversation}/workspace?path=a`],['GET',`${conversation}/workspace?path=docs/plan.md`],
        ['GET',`${conversation}/workspace?path=a&inline=true`],['GET',`${conversation}/workspace/file?path=a`],['GET',`${conversation}/workspace`],['GET','/api/v2/conversations/x/workspace?path=']]) {
        await assert.rejects(execute({recv:async()=>({...base,method,path:bad,body:null})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('run updates are read with GET only, one fixed page shape',async()=>{
    const conversation='/api/v2/conversations/00000000-0000-4000-8000-00000000000a';
    for(const path of [`${conversation}/updates?after_sequence=0&limit=100`,`${conversation}/updates?before_sequence=9223372036854775807&limit=100`]) {
        await execute({recv:async()=>({...base,method:'GET',path,body:null})},async(seen)=>{assert.equal(seen,path);return new Response('{}');});
    }
    for(const [method,bad] of [['POST',`${conversation}/updates?after_sequence=0&limit=100`],['GET',`${conversation}/updates`],['GET',`${conversation}/updates?after_sequence=0&limit=50`],
        ['GET',`${conversation}/updates?after_sequence=-1&limit=100`],['GET',`${conversation}/updates?after_sequence=0&limit=100&x=1`],['GET','/api/v2/conversations/x/updates?after_sequence=0&limit=100']]) {
        await assert.rejects(execute({recv:async()=>({...base,method,path:bad,body:null})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('GET polls revalidate with the last ETag and a 304 returns the kept body',async()=>{
    const path='/api/v2/sidebar';
    const get={...base,method:'GET',path,body:null};
    const first=await execute({recv:async()=>get},async(_,options)=>{
        assert.equal(options.headers['If-None-Match'],undefined);
        return new Response('{"entries":[1]}',{status:200,headers:{etag:'W/"synthetic-1"'}});
    });
    assert.deepEqual(first,{status:200,body:{entries:[1]}});
    const second=await execute({recv:async()=>get},async(_,options)=>{
        assert.equal(options.headers['If-None-Match'],'W/"synthetic-1"');
        assert.equal(options.cache,'no-store');
        return new Response(null,{status:304});
    });
    assert.deepEqual(second,{status:200,body:{entries:[1]}});
    // A failure forgets the kept body; writes never revalidate.
    await execute({recv:async()=>get},async()=>new Response('{"code":"x"}',{status:503}));
    await execute({recv:async()=>get},async(_,options)=>{
        assert.equal(options.headers['If-None-Match'],undefined);
        return new Response('{}');
    });
    await execute({recv:async()=>({...base,path:'/api/v2/sidebar/read',method:'PUT',body:{}})},async(_,options)=>{
        assert.equal(options.headers['If-None-Match'],undefined);
        return new Response('{}');
    });
});

test('owner desktop open uses a scoped cookie mutation and refuses unbound paths', async () => {
    const root='/api/v2/conversations/00000000-0000-4000-8000-000000000001/desktops';
    await execute({recv:async()=>({...base,method:'POST',path:root+'/example-desk/open',csrf:'synthetic-csrf',body:{}})},async(path,options)=>{
        assert.equal(path,root+'/example-desk/open');
        assert.equal(options.credentials,'same-origin');
        assert.equal(options.cache,'no-store');
        assert.equal(options.headers['x-orkestr-csrf'],'synthetic-csrf');
        assert.equal(options.headers.Authorization,undefined);
        return Response.json({url:'https://desktop.example.test/desktop-share/example?key=opaque',challenge_required:true});
    });
    for(const path of [root+'/../open',root+'/%2e%2e/open',root+'/example/open?redirect=1',root+'/example/share',root+'/example/open/extra'])
        await assert.rejects(execute({recv:async()=>({...base,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('global desk discovery and scoped lease actions use fixed cookie and CSRF paths',async()=>{
    const root='/api/v2/conversations/00000000-0000-4000-8000-000000000001/desktops/desk-a';
    for(const [method,path] of [['GET','/api/v2/desktops'],['GET','/api/v2/desktops?refresh=true'],...['acquire','release','reset'].map(a=>['POST',root+'/'+a])]) {
        await execute({recv:async()=>({...base,method,path,csrf:'synthetic-csrf',body:method==='GET'?null:{confirm:true}})},async(actual,options)=>{
            assert.equal(actual,path);assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-csrf'],method==='POST'?'synthetic-csrf':undefined);
            assert.equal(options.headers.Authorization,undefined);return Response.json({ok:true});
        });
    }
    for(const [method,path] of [['POST','/api/v2/desktops'],['POST','/api/v2/desktops?refresh=true'],['GET',root+'/reset'],['POST',root+'/cleanup'],['POST',root+'/../reset'],['GET','/api/v2/desktops?owner=other'],['GET','/api/v2/desktops?refresh=true&owner=other'],['POST',root+'/reset?force=true']])
        await assert.rejects(execute({recv:async()=>({...base,method,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('the desk sharing switch is one fixed path, read and replaced with CSRF',async()=>{
    const path='/api/v2/desktop-sharing';
    for(const method of ['GET','PUT']) {
        await execute({recv:async()=>({...base,method,path,csrf:'synthetic-csrf',body:method==='GET'?null:{expected_revision:0,share_all_desks:true}})},async(actual,options)=>{
            assert.equal(actual,path);assert.equal(options.method,method);assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-csrf'],method==='PUT'?'synthetic-csrf':undefined);
            assert.equal(options.headers.Authorization,undefined);return Response.json({schema_version:1,share_all_desks:true,revision:1,updated_at_ms:1});
        });
    }
    for(const [method,path] of [['POST','/api/v2/desktop-sharing'],['DELETE','/api/v2/desktop-sharing'],['GET','/api/v2/desktop-sharing?owner=other'],['PUT','/api/v2/desktop-sharing/extra'],['PUT','/api/v2/desktop-sharing/../desktops']])
        await assert.rejects(execute({recv:async()=>({...base,method,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('owner desk actions use only the fixed verbs with cookie and CSRF',async()=>{
    for(const action of ['start','stop','link']) {
        const path=`/api/v2/desktops/desk-a/${action}`;
        await execute({recv:async()=>({...base,method:'POST',path,csrf:'synthetic-csrf',body:{}})},async(actual,options)=>{
            assert.equal(actual,path);assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-csrf'],'synthetic-csrf');
            assert.equal(options.headers.Authorization,undefined);return Response.json({ok:true});
        });
    }
    for(const [method,path] of [['GET','/api/v2/desktops/desk-a/start'],['POST','/api/v2/desktops/desk-a/restart'],['POST','/api/v2/desktops/desk-a/cleanup'],['POST','/api/v2/desktops/../start'],['POST','/api/v2/desktops/desk-a/stop?force=true'],['POST','/api/v2/desktops/desk-a/link/extra'],['POST','/api/v2/desktops/UPPER/stop']])
        await assert.rejects(execute({recv:async()=>({...base,method,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('the owner frees a desk or ends viewing it with fixed DELETEs and nothing else',async()=>{
    for(const path of ['/api/v2/desktops/desk-a/reservation','/api/v2/desktops/desk-a/viewing']) {
        await execute({recv:async()=>({...base,method:'DELETE',path,csrf:'synthetic-csrf',body:null})},async(actual,options)=>{
            assert.equal(actual,path);assert.equal(options.method,'DELETE');assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-csrf'],'synthetic-csrf');assert.equal(options.body,undefined);
            return Response.json({desk:'desk-a',ended:1});
        });
    }
    for(const [method,path] of [['POST','/api/v2/desktops/desk-a/reservation'],['GET','/api/v2/desktops/desk-a/reservation'],['POST','/api/v2/desktops/desk-a/viewing'],['DELETE','/api/v2/desktops/../reservation'],['DELETE','/api/v2/desktops/desk-a/reservation?all=true'],['DELETE','/api/v2/desktops/desk-a/viewing/extra'],['DELETE','/api/v2/desktops/UPPER/reservation'],['DELETE','/api/v2/conversations/00000000-0000-4000-8000-000000000001/desktops/desk-a/reservation']])
        await assert.rejects(execute({recv:async()=>({...base,method,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('build identity read is restricted to the exact same-origin health GET', async () => {
    await execute({recv:async()=>({...base,method:'GET',path:'/api/v2/health',body:null})}, async(path, options)=>{
        assert.equal(path,'/api/v2/health');
        assert.equal(options.credentials,'same-origin');
        assert.equal(options.cache,'no-store');
        return Response.json({status:'ok'});
    });
    for (const [method,path] of [['POST','/api/v2/health'],['GET','/api/v2/health?url=https://example.invalid'],['GET','/api/v2/health/extra']]) {
        await assert.rejects(execute({recv:async()=>({...base,method,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('the UI no longer reads writes waiting for an Allow: writes apply on their own (ORK-810)', async () => {
    for (const [method,path] of [['GET','/api/v2/local-files/waiting'],['POST','/api/v2/local-files/waiting']]) {
        await assert.rejects(execute({recv:async()=>({...base,method,path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
    }
});

test('owner vault routes keep cookie and CSRF and never carry the sealed form', async () => {
    const id = 'vi_0123456789abcdef0123456789abcdef';
    for (const [method,path] of [['GET','/api/v2/vault'],['GET','/api/v2/vault/items'],['POST','/api/v2/vault/items'],['PATCH',`/api/v2/vault/items/${id}`],['DELETE',`/api/v2/vault/items/${id}`],['PUT',`/api/v2/vault/items/${id}/login`],['PUT',`/api/v2/vault/items/${id}/grants`],['POST','/api/v2/vault/import'],['GET','/api/v2/vault/audit']]) {
        await execute({recv:async()=>({...base,method,path,csrf:'synthetic-csrf',body:method==='GET'||method==='DELETE'?null:{}})},async(actual,options)=>{
            assert.equal(actual,path);assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-csrf'],method==='GET'?undefined:'synthetic-csrf');
            assert.equal(options.headers.Authorization,undefined);return Response.json({ok:true});
        });
    }
    for (const path of [`/api/v2/vault/items/${id}/sealed`,'/api/v2/vault/stored-login',`/api/v2/vault/items/${id}/../login`,'/api/v2/vault/items/not-an-id','/api/v2/vault/audit?limit=5','/api/v2/vault/items/vi_x'])
        await assert.rejects(execute({recv:async()=>({...base,method:'GET',path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('a refused vault address comes back as its 422 message for the form to show', async () => {
    const message = 'An address is required: a stored login is only used on the site it names';
    const result = await execute({recv:async()=>({...base,method:'POST',path:'/api/v2/vault/items',csrf:'synthetic-csrf',body:{name:'x',url:''}})},async()=>
        Response.json({code:'vault_address_required',message},{status:422}));
    assert.deepEqual([result.status,result.body.message],[422,message]);
});

test('owner credentials routes keep cookie and CSRF and admit only fixed shapes (ORK-826)', async () => {
    const paths = [['GET','/api/v2/credentials'],['POST','/api/v2/credentials'],['PATCH','/api/v2/credentials/synthetic-search'],
        ['PUT','/api/v2/credentials/synthetic-search/value'],['DELETE','/api/v2/credentials/synthetic-search?expected_revision=2%3A2026-01-01T00%3A00%3A00Z'],
        ['PATCH','/api/v2/credentials/vi_Synthetic_01'],['PUT','/api/v2/credentials/vi_Synthetic_01/value'],['DELETE','/api/v2/credentials/vi_Synthetic_01?expected_revision=7']];
    for (const [method,path] of paths) {
        await execute({recv:async()=>({...base,method,path,csrf:'synthetic-csrf',body:['POST','PATCH','PUT'].includes(method)?{}:null})},async(actual,options)=>{
            assert.equal(actual,path);
            assert.equal(options.credentials,'same-origin');
            assert.equal(options.headers['x-orkestr-csrf'],method==='GET'?undefined:'synthetic-csrf');
            return Response.json({ok:true});
        });
    }
    for (const path of ['/api/v2/credentials/../vault/items','/api/v2/credentials/Synthetic','/api/v2/credentials/a/b','/api/v2/credentials/x?expected_revision=a b',
        '/api/v2/credentials/x/value/extra','/api/v2/credentials?all=1','/api/v2/credentials/x?other=1'])
        await assert.rejects(execute({recv:async()=>({...base,method:'GET',path})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('the sites list is one fixed same-origin read (ORK-834)', async () => {
    await execute({recv:async()=>({...base,method:'GET',path:'/api/v2/sites',body:null,csrf:'synthetic-csrf'})},async(actual,options)=>{
        assert.equal(actual,'/api/v2/sites');
        assert.equal(options.method,'GET');
        assert.equal(options.credentials,'same-origin');
        assert.equal(options.headers['x-orkestr-csrf'],undefined);
        return Response.json({configured:true,sites:[]});
    });
    for (const [method,path] of [['POST','/api/v2/sites'],['DELETE','/api/v2/sites'],['GET','/api/v2/sites/notes'],['GET','/api/v2/sites?all=1'],
        ['GET','/api/v2/sites/../vault'],['GET','https://notes.sites.example.com/']])
        await assert.rejects(execute({recv:async()=>({...base,method,path,body:null})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('the owner\'s tools and apps list is one fixed same-origin read', async () => {
    await execute({recv:async()=>({...base,method:'GET',path:'/api/v2/app-links',body:null,csrf:'synthetic-csrf'})},async(actual,options)=>{
        assert.equal(actual,'/api/v2/app-links');
        assert.equal(options.method,'GET');
        assert.equal(options.credentials,'same-origin');
        assert.equal(options.headers['x-orkestr-csrf'],undefined);
        return Response.json({configured:true,links:[]});
    });
    for (const [method,path] of [['POST','/api/v2/app-links'],['PUT','/api/v2/app-links'],['DELETE','/api/v2/app-links'],['GET','/api/v2/app-links/vault'],
        ['GET','/api/v2/app-links?all=1'],['GET','/api/v2/app-links/../vault'],['GET','https://vault.example.com/ui/']])
        await assert.rejects(execute({recv:async()=>({...base,method,path,body:null})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});

test('Task Center and the task ledger allow scoped paths and retain mutation CSRF', async () => {
    const id = '00000000-0000-4000-8000-000000000001';
    for (const [method, path] of [
        ['GET', '/api/v2/ledger'], ['GET', '/api/v2/ledger/needs-you'],
        ['GET', `/api/v2/conversations/${id}/ledger/requests/${id}`],
        ['GET', '/api/v2/operator-alerts'],
        ['GET', '/api/v2/ledger/tasks'],
        ['GET', '/api/v2/ledger/tasks?closed=false'],
        ['GET', '/api/v2/ledger/tasks?closed=true&limit=50'],
        ['GET', `/api/v2/ledger/tasks?conversation=${id}&closed=false`],
        ['GET', `/api/v2/ledger/tasks/${id}`],
        ['GET', `/api/v2/ledger/conversations/${id}/tasks?cursor=more%2Btasks`],
        ['POST', `/api/v2/ledger/conversations/${id}/tasks-for-messages`],
        ['POST', '/api/v2/ledger/commands'],
        ['GET', '/api/v2/sidebar?include_hidden=true&include_goals=true'],
        ['GET', '/api/v2/task-center/counters'],
        ['GET', `/api/v2/task-center/tasks?status=ready_for_review&conversation=${id}&cursor=opaque%2Bfixture%26more&limit=50`],
        ['GET', '/api/v2/task-center/threads?cursor=more&limit=50'],
        ['GET', '/api/v2/task-center/threads?goals=with_goals&search=sample%20review&cursor=more%2Bthreads'],
        ['GET', '/api/v2/task-center/threads?goals=all&search='],
        ['GET', '/api/v2/task-center/threads?without_goals=true&limit=50'],
        ['GET', `/api/v2/task-center/goals?conversation=${id}`],
        ['POST', `/api/v2/task-center/goals?conversation=${id}`],
        ['PUT', `/api/v2/task-center/goals?conversation=${id}`],
        ['GET', `/api/v2/conversations/${id}/ledger/system-limits`],
        ['PUT', `/api/v2/conversations/${id}/ledger/system-limits`],
        ['PUT', `/api/v2/task-center/goals/${id}`],
        ['GET', `/api/v2/task-center/goals/${id}/history?before=42`],
        ['POST', '/api/v2/task-center/enrollment-plan'],
        ['GET', `/api/v2/task-center/enrollment-policy?conversation=${id}`],
        ['PUT', `/api/v2/task-center/enrollment-policy?conversation=${id}`],
    ]) {
        await execute({recv: async () => ({...base, method, path, csrf: 'synthetic-csrf', body: method === 'GET' ? null : {}})}, async (actual, options) => {
            assert.equal(actual, path);
            assert.equal(options.credentials, 'same-origin');
            assert.equal(options.headers.Authorization, undefined);
            assert.equal(options.headers['x-orkestr-csrf'], method === 'GET' ? undefined : 'synthetic-csrf');
            return Response.json({ok: true});
        });
    }
    for (const [method, path] of [
        ['POST', '/api/v2/ledger'], ['POST', '/api/v2/ledger/needs-you'],
        ['POST', `/api/v2/conversations/${id}/ledger/requests/${id}`],
        ['GET', `/api/v2/conversations/${id}/ledger/requests/${id}?answer=yes`],
        ['GET', `/api/v2/conversations/${id}/ledger/requests/../${id}`],
        ['POST', '/api/v2/operator-alerts'], ['GET', '/api/v2/operator-alerts?owner=synthetic'],
        ['PUT', '/api/v2/ledger/commands'],
        ['GET', '/api/v2/ledger/commands'],
        ['DELETE', `/api/v2/ledger/tasks/${id}`],
        ['POST', `/api/v2/ledger/tasks/${id}`],
        ['POST', `/api/v2/ledger/conversations/${id}/tasks`],
        ['GET', `/api/v2/ledger/conversations/${id}/tasks-for-messages`],
        ['PUT', `/api/v2/ledger/conversations/${id}/tasks-for-messages`],
        ['POST', `/api/v2/ledger/conversations/${id}/tasks-for-messages?cursor=more`],
        ['GET', `/api/v2/ledger/conversations/%2e%2e/${id}/tasks`],
        ['POST', `/api/v2/ledger/conversations/${id}/%2e%2e/tasks-for-messages`],
        ['POST', '/api/v2/sidebar?include_hidden=true&include_goals=true'],
        ['GET', '/api/v2/ledger/'],
        ['GET', '/api/v2/ledger/events?after=0'],
        ['GET', '/api/v2/ledger/tasks?closed=maybe'],
        ['GET', '/api/v2/ledger/tasks?closed=false&x=1'],
        ['GET', '/api/v2/ledger/tasks/not-a-task'],
        ['GET', `/api/v2/ledger/tasks/${id}/extra`],
        ['GET', `/api/v2/ledger/tasks/${id}/../x`],
        ['POST', '/api/v2/ledger/commands?x=1'],
        ['POST', '/api/v2/ledger/commands/'],
        ['GET', '//example.invalid/api/v2/ledger'],
        ['GET', '/api/v2/task-center/unknown-route'],
        ['GET', '/api/v2/task-center/tasks?status=typo&limit=50'],
        ['GET', '/api/v2/task-center/threads?cursor=more&unsupported=1&limit=50'],
        ['GET', '/api/v2/task-center/threads?goals=unknown'],
        ['GET', '/api/v2/task-center/threads?goals=all&goals=with_goals'],
        ['GET', '/api/v2/task-center/threads?search=sample&goals=with_goals'],
        ['DELETE', `/api/v2/task-center/goals?conversation=${id}`],
        ['PUT', `/api/v2/task-center/goals?conversation=${id}&all=true`],
        ['POST', `/api/v2/conversations/${id}/ledger/system-limits`],
        ['PUT', `/api/v2/conversations/${id}/ledger/system-limits?owner=other`],
        ['PUT', '/api/v2/conversations/all/ledger/system-limits'],
        ['DELETE', `/api/v2/task-center/goals/${id}`],
        ['PUT', `/api/v2/task-center/goals/%2e%2e/${id}`],
        ['POST', `/api/v2/task-center/goals/${id}/history`],
        ['GET', `/api/v2/task-center/goals?conversation=${id}&unsupported=1`],
        ['GET', '/api/v2/task-center/tasks/../counters'],
        ['PUT', '/api/v2/task-center/counters'],
        ['PUT', '/api/v2/task-center/tasks'],
        ['POST', '/api/v2/task-center/threads'],
        ['POST', '/api/v2/task-center/enrollment-apply'],
        ['POST', '/api/v2/task-center/enrollment-undo'],
    ]) {
        await assert.rejects(execute({recv: async () => ({...base, method, path})}, () => assert.fail('fetch must not run')), /Invalid API path/, `${method} ${path}`);
    }
});

test('viewer consent is scoped to one chat and desk with same-origin CSRF',async()=>{
    const path='/api/v2/conversations/00000000-0000-4000-8000-000000000001/desktops/demo/allow-while-viewing';
    const body={binding_revision:2, grant_generation:1};
    await execute({recv:async()=>({...base,method:'POST',path,csrf:'synthetic-csrf',body})},async(actual,options)=>{
        assert.equal(actual,path);
        assert.equal(options.credentials,'same-origin');
        assert.equal(options.headers['x-orkestr-csrf'],'synthetic-csrf');
        assert.deepEqual(JSON.parse(options.body),body);
        return Response.json({ok:true});
    });
    for (const [method,bad] of [['GET',path],['DELETE',path],['POST',path+'?force=true'],['POST',path.replace('/demo/','/../')],['POST','/api/v2/desktops/demo/allow-while-viewing']])
        await assert.rejects(execute({recv:async()=>({...base,method,path:bad,body})},()=>assert.fail('fetch must not run')),/Invalid API path/);
});
