import test from 'node:test';
import assert from 'node:assert/strict';
import {selectedConversation,conversationFragment,selectedV1Link,keepsFragment} from '../src/selected_conversation.mjs';
const id='00000000-0000-4000-8000-00000000000a';
test('only an exact canonical conversation presentation pointer survives reload',()=>{
 assert.equal(selectedConversation(`#conversation/${id.toUpperCase()}`),id);
 assert.equal(conversationFragment(id),`#conversation/${id}`);
 assert.equal(selectedConversation(`#conversation/${id}/timers`),id);
 assert.equal(selectedConversation(`#conversation/${id}/tracker`),id);
 assert.equal(keepsFragment(`#conversation/${id}/tracker`,id),true);
 assert.equal(selectedConversation(`#conversation/${id}/request/${id}`),id);
 assert.equal(keepsFragment(`#conversation/${id}/request/${id}`,id),true);
 for(const query of ['?', '?approve=true', '?answer=yes']) {
  assert.equal(selectedConversation(`#conversation/${id}/request/${id}${query}`),null);
  assert.equal(keepsFragment(`#conversation/${id}/request/${id}${query}`,id),false);
 }
 assert.equal(selectedConversation(`#conversation/${id}/request/00000000-0000-0000-0000-000000000000`),null);
 // Every conversation destination keeps its own URL across reload (ORK-786 adds Files).
 for(const slug of ['chat','work','files','history','projects','timers','tracker','memory','live-map','settings']){
  assert.equal(selectedConversation(`#conversation/${id}/${slug}`),id,slug);
  assert.equal(keepsFragment(`#conversation/${id}/${slug}`,id),true,slug);
 }
 for(const hash of ['',`#conversation/${id}/extra`,`#conversation/${id}/host`,`#conversation/${id}?owner=x`,`#conversation/%30${id.slice(1)}`,'#conversation/00000000-0000-0000-0000-000000000000','https://elsewhere.invalid/#conversation/'+id]) assert.equal(selectedConversation(hash),null);
});
test('old V1 deep links are read only in their exact redirected form',()=>{
 const ins='ins_AAAAAAAAAAAAAAAAAAAAAA', thr='thr_AAAAAAAAAAAAAAAAAAAAAQ';
 assert.deepEqual(selectedV1Link(`#v1-link/${ins}/${thr}`),[ins,thr]);
 for(const hash of ['',`#v1-link/${thr}`,`#v1-link/${ins}/${thr}/x`,`#v1-link/${ins}/thr_short`,`#v1-link/${ins}/${thr}?x=1`,`#conversation/${id}`]) assert.equal(selectedV1Link(hash),null);
});
test('fragment construction refuses arbitrary navigation and empty identity',()=>{
 for(const input of ['',null,'../admin',id+'?x=1']) assert.throws(()=>conversationFragment(input));
});
test('host, V1 and tab fragments survive reselecting the same conversation',()=>{
 for(const hash of ['#host','#host/details?range=24h','#v1/group-a',`#conversation/${id}/timers`]) assert.equal(keepsFragment(hash,id),true,hash);
 for(const hash of ['',`#conversation/${id}`,`#conversation/00000000-0000-4000-8000-00000000000b/timers`,'#hostile']) assert.equal(keepsFragment(hash,id),false,hash);
});
test('a question permalink selects and preserves only its source conversation',()=>{
 const event='00000000-0000-4000-8000-00000000000b';
 const link=`#conversation/${id}?question=${event}&at=15`;
 assert.equal(selectedConversation(link),id);
 assert.equal(keepsFragment(link,id),true);
 assert.equal(keepsFragment(link,event),false);
 assert.equal(selectedConversation(`#conversation/${id}?question=${event}&at=0`),null);
 assert.equal(selectedConversation(`${link}&owner=x`),null);
});
test('an original input bookmark retains the exact history location',()=>{
 const message='00000000-0000-4000-8000-00000000000b';
 const link=`#conversation/${id}/history?input=${message}&at=15`;
 assert.equal(selectedConversation(link),id);
 assert.equal(keepsFragment(link,id),true);
 assert.equal(keepsFragment(link,message),false);
 assert.equal(selectedConversation(`${link}&extra=1`),null);
 assert.equal(selectedConversation(`#conversation/${id}/history?input=${message}&at=0`),null);
});
test('source bookmarks reject incomplete, nil and out-of-range identities',()=>{
 const message='00000000-0000-4000-8000-00000000000b';
 const nil='00000000-0000-0000-0000-000000000000';
 for(const prefix of [`#conversation/${id}?question=`, `#conversation/${id}/history?input=`]) {
  assert.equal(selectedConversation(`${prefix}${message}&at=9223372036854775807`),id);
  for(const tail of [message, `${nil}&at=15`, `${message}&at=01`, `${message}&at=-1`,
   `${message}&at=9223372036854775808`, `${message}&at=15&approve=true`]) {
   const link=prefix+tail;
   assert.equal(selectedConversation(link),null,link);
   assert.equal(keepsFragment(link,id),false,link);
  }
 }
});
test('Orkestr settings are global: no conversation pointer, kept when the default conversation is selected (ORK-789)',()=>{
 assert.equal(selectedConversation('#settings'),null);
 for(const selected of [null,id]) assert.equal(keepsFragment('#settings',selected),true);
 for(const hash of ['#settings/x','#settingsx',`#conversation/${id}/orkestr-settings`]) assert.equal(keepsFragment(hash,id),false,hash);
 assert.equal(selectedConversation(`#conversation/${id}/orkestr-settings`),null);
});
test('the Sites page is global: kept when the default conversation is selected on reload (ORK-834)',()=>{
 assert.equal(selectedConversation('#sites'),null);
 for(const selected of [null,id]) assert.equal(keepsFragment('#sites',selected),true);
 for(const hash of ['#sites/x','#sitesx',`#conversation/${id}/sites`]) assert.equal(keepsFragment(hash,id),false,hash);
});
test('the Apps page is global: kept when the default conversation is selected on reload',()=>{
 assert.equal(selectedConversation('#apps'),null);
 for(const selected of [null,id]) assert.equal(keepsFragment('#apps',selected),true);
 for(const hash of ['#apps/x','#appsx',`#conversation/${id}/apps`]) assert.equal(keepsFragment(hash,id),false,hash);
});

test('Task Center bookmarks survive discovery of the default conversation',()=>{
 for(const hash of ['#ledger','#ledger/all','#ledger/threads',`#ledger/all?status=waiting&conversation=${id}`]) {
  assert.equal(keepsFragment(hash,id),true,hash);
  assert.equal(selectedConversation(hash),null,hash);
 }
 for(const hash of ['#ledger-other','#ledger/all/other','#ledger/other']) assert.equal(keepsFragment(hash,id),false,hash);
});
