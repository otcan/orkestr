"""Explicit Root-only actual Core restart, queued input and natural timer hold.

Disposable synthetic service/native fixtures only; no live credentials or sends.
"""
import argparse
import json
import os
from pathlib import Path
import sqlite3
import threading
import time
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from identity_split_service_http import Rehearsal, wait


class MaintenanceRehearsal(Rehearsal):
    def __init__(self, binary, expected_source):
        super().__init__(binary)
        self.expected_source=expected_source

    def read(self, query, parameters=(), *, manager=False):
        database=(self.package.ledger_directory/'budget.sqlite3' if manager
                  else self.package.data/'core.sqlite3')
        with sqlite3.connect(database.as_uri()+'?mode=ro',uri=True) as db:
            db.execute('PRAGMA query_only=ON')
            return db.execute(query,parameters).fetchall()

    def stop_instance(self):
        self.pump_stop.set()
        self.pump.join(timeout=3)
        assert not self.pump.is_alive()
        assert self.manager.close(), 'ordinary managed shutdown custody failed'
        self.process.stderr.close()
        self.manager=None
        self.process=None
        self.pump_stop=threading.Event()

    def install_maintenance_marker(self):
        marker=self.fixture.root/'operator-maintenance'
        marker.write_text('synthetic owner publication in progress\n')
        marker.chmod(0o600)
        beta=self.package.root/'beta.json'
        value=json.loads(beta.read_text())
        value['deploy_maintenance_marker']=str(marker)
        beta.write_text(json.dumps(value))
        return marker

    def run_maintenance(self):
        self.initialize_core()
        marker=self.install_maintenance_marker()
        token=self.fixture.root/'timer-token'
        token.write_text(self.token)
        token.chmod(0o600)
        os.chown(token,self.package.authority_uid,self.gid)
        timer=self.fixture.root/'timer-config'
        timer.write_text(json.dumps({'schema_version':1,'machine_token_file':str(token)}))
        timer.chmod(0o600)
        os.chown(timer,self.package.authority_uid,self.gid)
        service=self.package.root/'service.json'
        value=json.loads(service.read_text())
        value['timer_config']=str(timer)
        service.write_text(json.dumps(value))
        self.refresh_manifest()
        self.start_rehearsal()
        first_pid=self.process.pid
        path=f'/api/v2/conversations/{self.conversation}'
        post={'client_message_id':'synthetic-maintenance-input',
              'text':'synthetic ordinary HTTP input 1','author':'owner'}
        status,receipt=self.request(path+'/messages','POST',post,window_intent='automatic')
        assert status==202 and receipt.get('window_queued') is True,(status,receipt)
        import uuid
        namespace=str(uuid.uuid4())
        status,imported=self.request('/api/v2/timers/import','POST',{
            'namespace':namespace,'source_namespace':'synthetic-maintenance','source_timer_id':'due-once',
            'source_enabled':True,'schedule':{'kind':'once','due_ms':int(time.time()*1000)+1500},
            'conversation_id':self.conversation,'label':'Synthetic held timer','source_thread_id':'synthetic-thread'})
        assert status==200,(status,imported)
        status,enabled=self.request('/api/v2/timers/'+namespace+'/enable','POST',{
            'expected_revision':1,'request_key':'synthetic-maintenance-enable',
            'conversation_id':self.conversation,'text':'synthetic ordinary HTTP input 2'})
        assert status==200,(status,enabled)
        def held():
            time.sleep(2)
            assert not self.pump_errors,self.pump_errors
            assert self.read('SELECT count(*) FROM production_runs')==[(0,)]
            assert self.read('SELECT count(*) FROM execution_windows')==[(0,)]
            assert self.read('SELECT count(*) FROM dormant_timer_inputs')==[(0,)]
            assert self.read("SELECT count(*) FROM execution_window_queue WHERE state='queued'")==[(1,)]
            assert marker.exists()
        held()
        self.stop_instance()
        # Legacy startup cleanup is deliberately exercised beside the persistent
        # Root marker: it must not resume either queued work or the due timer.
        (self.package.data/'deploy-drain.request').write_text('stale process drain\n')
        self.start_rehearsal()
        assert self.process.pid!=first_pid
        assert not (self.package.data/'deploy-drain.request').exists()
        assert self.request(path+'/messages','POST',post,window_intent='automatic')==(200,receipt)
        held()
        marker.unlink()  # Root publication point; Core cannot unlink this file.
        def accepted():
            assert not self.pump_errors,self.pump_errors
            rows=self.read("SELECT id FROM production_runs WHERE message_id=? AND role='deep' AND state='succeeded'",(receipt['message_id'],))
            return rows[0] if rows else None
        run=wait(accepted,'held HTTP input dispatches without a window request',seconds=35)
        assert self.request(path+'/messages','POST',post,window_intent='automatic')==(200,receipt)
        wait(lambda:self.read('SELECT count(*) FROM dormant_timer_inputs')==[(1,)],
             'due timer fires exactly once after Root publication',seconds=15)
        timer_run=wait(lambda:self.read("SELECT r.id FROM production_runs r JOIN dormant_timer_inputs i ON i.message_id=r.message_id WHERE r.role='deep' AND r.state='succeeded'"),
                       'deferred timer provider result accepted before cleanup',seconds=35)
        self.paired_adapter_post()
        self.legacy_browser_post()
        # Refuse the exact broker retirement after the server commits Core's
        # close. A replacement controller must repair that record before
        # it spends the next post's opening intent.
        from codex_bounded.trust import Refused
        predecessor=self.read("SELECT id FROM execution_windows WHERE generation=1")[0][0]
        dispatch=self.manager.dispatch
        interrupted=threading.Event()
        def withhold_retirement(request,*args,**kwargs):
            if request.get('window_id')==predecessor and request['operation'] in ('retire','reconcile'):
                interrupted.set()
                raise Refused('original_cleanup_proof_missing')
            return dispatch(request,*args,**kwargs)
        self.manager.dispatch=withhold_retirement
        next_post={
            'client_message_id':'synthetic-maintenance-successor',
            'text':'synthetic ordinary HTTP input 4',
        }
        next_status,next_receipt=self.request(path+'/messages','POST',next_post,window_intent='automatic')
        assert next_status==202 and next_receipt.get('window_queued') is True
        wait(interrupted.is_set,'Core close attempted the broker retirement',seconds=15)
        assert self.read("SELECT state FROM execution_windows WHERE id=?",(predecessor,))==[('closed',)]
        assert self.read("SELECT state FROM windows WHERE id=?",(predecessor,),manager=True)[0][0]!='retired'
        assert self.read("SELECT state FROM execution_window_queue WHERE event_id=?",
                         (next_receipt['event_id'],))==[('queued',)]
        interrupted_pid=self.process.pid
        self.stop_instance()
        self.start_rehearsal()
        assert self.process.pid!=interrupted_pid
        assert self.request(path+'/messages','POST',next_post,window_intent='automatic')==(200,next_receipt)
        wait(lambda:self.read("SELECT id FROM production_runs WHERE event_id=? AND role='deep' AND state='succeeded'",
                              (next_receipt['event_id'],)),
             'the next automatic post opens after broker retirement repair',seconds=35)
        assert self.read("SELECT generation FROM execution_windows WHERE input_event_id=?",
                         (next_receipt['event_id'],))==[(2,)]
        second_pid=self.process.pid
        self.stop_instance()
        self.start_rehearsal()
        assert self.process.pid!=second_pid
        assert self.request(path+'/messages','POST',post,window_intent='automatic')==(200,receipt)
        assert self.read("SELECT id FROM production_runs WHERE event_id=? AND role='deep'",
                         (receipt['event_id'],))==[run]
        assert self.read("SELECT count(*) FROM execution_window_inputs WHERE event_id=?",
                         (receipt['event_id'],))==[(1,)]
        assert self.read("SELECT request_id FROM admissions WHERE event_id=?",
                         (receipt['event_id'],),manager=True)==[('owner-post:'+receipt['event_id'],)]
        source=self.request('/api/v2/health')[1]['build']['source_commit']
        assert source==self.expected_source, 'exact source-stamped server required'
        return {'actual_http_restart':True,'root_hold_survived_restart':True,
                'queued_input_run':run[0],'adapter_input_single_admission':True,'natural_due_timer_fires':1,'timer_run':timer_run[0][0],'actual_provider':False,
                'live_activation':False,'source':source}

    def legacy_browser_post(self):
        path=f'/api/v2/conversations/{self.conversation}'
        key='synthetic-legacy-browser'
        post={'client_message_id':key,'text':'synthetic ordinary HTTP input 5','author':'owner'}
        status,receipt=self.request(path+'/messages','POST',post,window_intent=None)
        assert status==202 and 'window_queued' not in receipt,(status,receipt)
        status,prior=self.request(path+'/window')
        assert status==200 and prior['state']=='active',prior
        intent={'request_key':'synthetic-legacy-browser-window','input_message_id':receipt['message_id'],
                'input_event_id':receipt['event_id'],'input_request_key':key,'window_id':prior['window_id'],
                'expected_generation':prior['generation'],'predecessor_window_id':None}
        status,admission=self.request(path+'/window','POST',intent)
        assert status==201 and admission['input_event_id']==receipt['event_id'],(status,admission)
        event=(receipt['event_id'],)
        wait(lambda:self.read("SELECT id FROM production_runs WHERE event_id=? AND role='deep' AND state='succeeded'",event),
             'old browser two-step send reaches Deep',seconds=35)
        assert self.request(path+'/window','POST',intent)[0]==200
        assert self.read("SELECT request_id FROM admissions WHERE event_id=?",event,manager=True)==[
            ('synthetic-legacy-browser-window',)]

    def crash_after_broker_admit(self):
        from codex_bounded.trust import process
        from codex_service.ownership import Adopted

        # A separate fixture gives this fresh conversation its own native
        # thread and broker ledger, without disturbing the restart above.
        self.initialize_core()
        marker=self.install_maintenance_marker()
        self.refresh_manifest()
        self.start_rehearsal()
        path=f'/api/v2/conversations/{self.conversation}/messages'
        post={'client_message_id':'synthetic-crash-after-admit','text':'synthetic ordinary HTTP input 6'}
        status,receipt=self.request(path,'POST',post,window_intent='automatic')
        assert status==202 and receipt.get('window_queued') is True
        event=(receipt['event_id'],)
        dispatch=self.manager.dispatch
        original=self.process
        interrupted=threading.Event()
        def kill_before_admit_reply(request,*args,**kwargs):
            result=dispatch(request,*args,**kwargs)
            if request['operation']=='admit' and request['input_event_id']==event[0]:
                assert result['ok'] and result['fresh_window']
                assert original is self.manager.child
                self.pump_stop.set()
                original.kill()
                assert original.wait(timeout=3)==-9
                interrupted.set()
            return result
        self.manager.dispatch=kill_before_admit_reply
        marker.unlink()
        wait(interrupted.is_set,'broker durably admitted the opener before Core received its reply',seconds=15)
        self.pump.join(timeout=3)
        assert not self.pump.is_alive() and not self.pump_errors,self.pump_errors
        assert original.wait(timeout=3)==-9
        first=self.read("SELECT w.id,w.credential_issued FROM execution_windows w WHERE input_event_id=?",event)
        assert len(first)==1 and first[0][1]==0,first
        assert self.read("SELECT w.attempts,w.reserved_bytes FROM windows w JOIN admissions a ON a.window_id=w.id WHERE a.event_id=?",
                         event,manager=True)==[(0,0)]
        self.manager.close()  # The intentionally killed Core reports a failed shutdown.
        original.stderr.close()
        self.manager=self.process=None
        assert not Adopted.children(process(os.getpid())), 'the crashed fixture left an owned child'
        self.pump_stop=threading.Event()
        self.start_rehearsal()
        assert self.request(path,'POST',post,window_intent='automatic')==(200,receipt)
        wait(lambda:self.read("SELECT id FROM production_runs WHERE event_id=? AND role='deep' AND state='succeeded'",event),
             'acknowledged, unused opening is retired and retried after Core restart',seconds=85)
        assert self.read("SELECT state,outcome,attempts,reserved_bytes,run_id,terminal_event_id FROM windows WHERE id=?",
                         (first[0][0],),manager=True)==[('retired','failed',0,0,None,None)]
        assert self.read("SELECT request_id FROM admissions WHERE event_id=? ORDER BY rowid",event,manager=True)==[
            ('owner-post:'+event[0],),('owner-post:'+event[0]+':retry1',)]
        assert self.read("SELECT count(*) FROM production_runs WHERE event_id=? AND role='deep'",event)==[(1,)]
        assert self.request(path,'POST',post,window_intent='automatic')==(200,receipt)
        assert self.request('/api/v2/health')[1]['build']['source_commit']==self.expected_source
        return {'post_admit_crash_run':True}

    def paired_adapter_post(self):
        # Exercise the WhatsApp adapter's real HTTP client in browser auth
        # mode, where the explicit-intent header is what selects this path.
        sys.path.insert(0,str(Path(__file__).resolve().parents[2]))
        from v2.compat.v1_runtime.rust_client import RustClient

        credentials=self.fixture.root/'synthetic-adapter-credentials.json'
        credentials.write_text(json.dumps({
            'username':'synthetic-owner','password':'synthetic-password-split-identity',
        }))
        credentials.chmod(0o600)
        client=RustClient(conversation_id=self.conversation,origin=self.origin,
                          loopback_url=self.origin,credentials_path=credentials,
                          expected_owner=self.owner,expected_source=self.expected_source)
        key='synthetic-whatsapp-input'
        post={'client_message_id':key,'text':'synthetic ordinary HTTP input 3','author':'owner'}
        status,receipt=client.request('POST','/messages',post,allowed=(202,))
        assert status==202 and not receipt.get('window_queued'),(status,receipt)
        event=(receipt['event_id'],)
        assert self.read("SELECT count(*) FROM execution_window_queue WHERE event_id=?",event)==[(0,)]
        _,current=client.request('GET','/window',allowed=(200,204))
        intent=client.window_request(receipt,key,'synthetic-whatsapp-window',current)
        status,admission=client.request('POST','/window',intent,allowed=(201,202))
        assert admission['input_event_id']==event[0],(status,admission)
        wait(lambda:self.read("SELECT id FROM production_runs WHERE event_id=? AND role='deep' AND state='succeeded'",event),
             'explicit adapter input runs once',seconds=35)
        assert client.request('POST','/messages',post)==(200,receipt)
        client.request('POST','/window',intent,allowed=(200,202))
        assert self.read("SELECT request_key FROM execution_window_inputs WHERE event_id=?",event)==[
            ('synthetic-whatsapp-window',)]
        assert self.read("SELECT count(*) FROM production_runs WHERE event_id=? AND role='deep'",event)==[(1,)]
        assert self.read("SELECT request_id FROM admissions WHERE event_id=?",event,manager=True)==[
            ('synthetic-whatsapp-window',)]


def rehearse(case, scenario, report):
    try:
        report.update(scenario(case))
    except BaseException as error:
        report['error']=type(error).__name__+': '+str(error)
        report['manager_errors']=case.pump_errors
        for key,query in {
            'windows':'SELECT generation,state FROM execution_windows',
            'runs':'SELECT role,state,dispatch_state FROM production_runs',
            'inbox':'SELECT state,claim_generation FROM reasoning_inbox',
            'queue':'SELECT state,withdrawal FROM execution_window_queue',
            'timers':'SELECT count(*) FROM dormant_timer_inputs',
            'observations':'SELECT kind,receipt_state FROM production_observations',
        }.items():
            try:report[key]=case.read(query)
            except sqlite3.Error:pass
        report['native_claims']=[json.loads(p.read_text()) for p in (case.package.ledger_directory/'launches').glob('*.json')]
        trace=case.fixture.account/'sessions/synthetic-role.jsonl'
        if trace.exists():report['native_trace']=trace.read_text()[-8192:]
        status=case.package.data/'deploy-drain.status.json'
        if status.exists():report['drain']=json.loads(status.read_text())
        if case.process and case.process.stderr:
            os.set_blocking(case.process.stderr.fileno(),False)
            try:report['synthetic_stderr']=os.read(case.process.stderr.fileno(),16384).decode(errors='replace')
            except BlockingIOError:pass
        raise
    finally:
        try:
            case.close()
            report['cleanup_completed']=True
        except BaseException as error:
            report['cleanup_error']=type(error).__name__+': '+str(error)
            raise


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary');parser.add_argument('--report',required=True)
    parser.add_argument('--source-commit',required=True)
    parser.add_argument('--post-admit-crash',action='store_true')
    args=parser.parse_args()
    assert len(args.source_commit)==40 and all(c in "0123456789abcdef" for c in args.source_commit)
    # Each invocation is its own Linux subreaper for the managed service.
    scenario=(MaintenanceRehearsal.crash_after_broker_admit if args.post_admit_crash
              else MaintenanceRehearsal.run_maintenance)
    report={'passed':False,'scenario':scenario.__name__}
    try:
        rehearse(MaintenanceRehearsal(args.binary,args.source_commit),scenario,report)
        report['passed']=True
    finally:
        fd=os.open(args.report,os.O_CREAT|os.O_WRONLY|os.O_TRUNC,0o600)
        with os.fdopen(fd,'w') as stream:json.dump(report,stream,indent=2)
    print(f'synthetic {scenario.__name__} passed')

if __name__=='__main__':main()
