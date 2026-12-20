"""Synthetic checks for audited reductions, without starting Polaris."""
from contextlib import closing
import importlib.util
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest

path=Path(__file__).with_name('audit-batch.py')
spec=importlib.util.spec_from_file_location('audit_batch',path)
audit=importlib.util.module_from_spec(spec);spec.loader.exec_module(audit)
FIRST='10000000-0000-4000-8000-000000000001'
SECOND='10000000-0000-4000-8000-000000000002'
THIRD='10000000-0000-4000-8000-000000000003'
t=lambda n:f'2026-01-02T00:00:{n:02d}+00:00'
SECRET='synthetic-personal-content-must-not-be-reported'

def seed(p):
    with closing(sqlite3.connect(p)) as c, c:
        c.executescript("""
CREATE TABLE tasks(id,status,created_at,updated_at,memory_enabled,owner_task_id);
CREATE TABLE events(task_id,seq,timestamp,agent_id,kind_type,input_tokens,output_tokens,cached_tokens,kind_json);
CREATE TABLE agent_nodes(task_id,id,role);
CREATE TABLE memory_jobs(id,task_id);
CREATE TABLE task_request_costs(task_id,state);
CREATE TABLE chat_messages(task_id,id,kind,sender_type,private,seq,body);
CREATE TABLE chat_deliveries(message_id,status);
CREATE TABLE chat_recipients(message_id,role);
CREATE TABLE context_state(task_id,agent_id,stream,body);
""")
        for id,s,e in [(FIRST,1,10),(SECOND,3,20),(THIRD,6,10)]:
            c.execute("INSERT INTO tasks VALUES(?, 'succeeded', ?,?,0,NULL)",(id,t(s),t(e)))
            c.executemany('INSERT INTO agent_nodes VALUES(?,?,?)',[(id,'not-emitted-executor','assistant'),(id,'not-emitted-qa','quality_gate')])
        kinds=[
          (2,'role_activity',{'role':'assistant','status':'running','model':'synthetic-model','summary':SECRET},'not-emitted-executor',0,0,None),
          (4,'tool_call',{'tool':'run','command':SECRET,'file':SECRET,'exit_code':2,'required':True,'error':SECRET},'not-emitted-executor',0,0,None),
          (5,'role_activity',{'role':'assistant','status':'completed','model':'synthetic-model','summary':SECRET},'not-emitted-executor',12,5,8),
          (6,'role_activity',{'role':'quality_gate','status':'completed','model':'synthetic-model','summary':SECRET},'not-emitted-qa',10,3,None),
          (7,'quality_review',{'subject':'not-emitted-executor','passed':True,'reason':SECRET,'checks':[SECRET],'evidence':[SECRET,SECRET]},'not-emitted-qa',0,0,None)
        ]
        for seq,(n,kind,body,agent,inp,out,cached) in enumerate(kinds,1):
            c.execute('INSERT INTO events VALUES(?,?,?,?,?,?,?,?,?)',(FIRST,seq,t(n),agent,kind,inp,out,cached,json.dumps(body)))
        c.execute('INSERT INTO events VALUES(?,?,?,?,?,?,?,?,?)',(THIRD,1,t(8),'outside','role_activity',999999,999999,0,'{}'))
        m=lambda n,body,k,sender,tms: c.execute("INSERT INTO chat_messages VALUES(?,?,?,?,0,?,?)",(FIRST,n,k,sender,tms,json.dumps({'timestamp':t(tms),**body,'content':SECRET})))
        m('receipt',{'tool':{'kind':'run','duration_ms':13,'stdout':SECRET}},'tool','role',4)
        m('peer',{'sender':{'type':'conversation','role':{'task_id':SECOND}}},'message','conversation',5)
        m('outside',{'sender':{'type':'conversation','role':{'task_id':THIRD}}},'message','conversation',6)
        m('final',{'artifacts':[{'name':SECRET,'sha256':SECRET}]},'delivery','role',8)
        c.execute("INSERT INTO chat_deliveries VALUES('peer','delivered')")
        c.execute("INSERT INTO chat_recipients VALUES('peer','not-emitted-executor')")
        c.execute('INSERT INTO context_state VALUES(?,?,?,?)',(FIRST,'not-emitted-executor','agent-cursors',json.dumps(
            {'cursors':{'guidance:synthetic':{'through':5},'irrelevant':{'through':100}}})))
        c.execute('INSERT INTO context_state VALUES(?,?,?,?)',(FIRST,'not-emitted-executor','executor',json.dumps(
            {'agent_session': SECRET,'project_peers':{'peers':[{'task_id':SECOND,'status':'running','same_workspace':True,'goal':SECRET}]}})))

class CollectAudit(unittest.TestCase):
    def test_scope_and_model_receipt(self):
        with tempfile.TemporaryDirectory() as d:
            db=Path(d)/'polaris.db';seed(db)
            log1=[{'kind':'request_sent','at':t(0)},{'kind':'subscribed','at':t(2)},
                  {'kind':'model_bindings','models':[{'role':'assistant','model':'synthetic-model','effort':'high','pinned_provider':True}]},
                  {'kind':'runtime_event','seq':2},{'kind':'runtime_event','seq':2},
                  {'kind':'progress','recorded':{'input_tokens':22,'metered_events':2}},
                  {'kind':'progress','recorded':{'input_tokens':22,'metered_events':2}}]
            x=audit.rollup(db,{'alpha':FIRST,'beta':SECOND},'synthetic-model',{'alpha':log1},[],audit.stamp(t(24)))
            a=x['tasks']['alpha']; b=x['tasks']['beta']
            self.assertEqual(a['request_to_created_s'],1)
            self.assertEqual(a['created_to_subscription_s'],1)
            self.assertEqual(a['duration_s'],9)
            self.assertEqual(a['first_tool_s'],3)
            self.assertEqual(a['bindings_reported']['assistant'],[{'model_matches':True,'effort':'high','pinned_provider':True}])
            self.assertEqual(a['wire_capture']['not_captured_count'],4)
            self.assertEqual(a['wire_capture']['replayed_event_rows'],1)
            self.assertEqual(a['wire_capture']['repeated_lifetime_usage_snapshots'],1)
            self.assertEqual(a['qa_observation'],'verdict_observed')
            self.assertEqual(b['qa_observation'],'not_observed')
            self.assertIsNone(a['provider_context_peak_tokens'])
            self.assertEqual(a['recorded_usage_total']['metered_events'],2)
            self.assertEqual(a['recorded_usage_total']['input_including_cached'],22)
            self.assertEqual(a['recorded_usage_total']['cached_input_known'],8)
            self.assertEqual(a['recorded_usage_total']['input_cache_breakdown_missing'],10)
            self.assertIsNone(b['recorded_usage_total'])
            self.assertIsNone(b['wire_capture'])
            self.assertEqual(a['tool_errors'],{'run':1})
            self.assertEqual(a['receipts_with_duration']['run']['sum_ms'],13)
            self.assertEqual(a['qa_verdicts'][0]['checks'],1)
            self.assertEqual(a['qa_verdicts'][0]['evidence'],2)
            self.assertEqual(a['peer_deliveries_observed'][0]['from'],'beta')
            self.assertEqual(a['latest_peer_directory_in_checkpoint'],[{'item':'beta','same_workspace':True,'status':'running'}])
            self.assertEqual(a['peer_deliveries_observed'][1]['from'],'outside_batch')
            self.assertTrue(a['peer_deliveries_observed'][0]['agent_cursor_accepted'])
            self.assertFalse(a['peer_deliveries_observed'][1]['agent_cursor_accepted'])
            self.assertEqual(a['tree'][0]['deliveries'][0]['artifact_count'],1)
            self.assertEqual(x['batch']['wall_s'],19)
            self.assertEqual(x['batch']['sum_task_wall_s'],26)
            self.assertEqual(x['batch']['seconds_by_concurrent_tasks'],{'1':12,'2':7})
            text=json.dumps(x)
            for prohibited in (SECRET,FIRST,SECOND,THIRD,'not-emitted-executor','999999'):
                self.assertNotIn(prohibited,text)
            with self.assertRaises(ValueError):
                audit.rollup(db,{'alpha':FIRST,'beta':FIRST},'synthetic-model',{},[])

    def test_process_scope_and_pid_reuse(self):
        p=lambda pid,started,cpu,scope='polaris':dict(pid=pid,started=started,cpu_s=cpu,scope=scope,footprint_bytes=4*1024**2,read_bytes=cpu*10)
        row=lambda n,procs:dict(time=n,files={'db':n},processes=procs)
        xs=[row(0,[p(1,0,200)]),row(2,[p(1,0,201),p(2,1,100,'shared_antigravity')]),
            row(4,[p(1,0,203),p(2,1,200,'shared_antigravity')]),row(6,[p(1,6,0)]),row(8,[p(1,6,1)])]
        stats=audit.summarize_resources(xs,1,8)
        self.assertEqual(stats['cpu_s'],3)
        self.assertEqual(stats['disk_read_B'],30)
        self.assertEqual(stats['distinct_processes'],2)
        self.assertEqual(stats['footprint_p50_MiB'],4)
        self.assertEqual(stats['DB_and_sidecars_length_delta_B'],{'db':6})

    def test_resume_boundary_isolates_new_actions_and_settlement_from_cumulative_progress(self):
        with tempfile.TemporaryDirectory() as d:
            db=Path(d)/'polaris.db';seed(db)
            child='10000000-0000-4000-8000-000000000004'
            with closing(sqlite3.connect(db)) as c, c:
                c.execute('UPDATE tasks SET updated_at=? WHERE id=?',(t(22),FIRST))
                c.execute("UPDATE tasks SET status='failed',updated_at=? WHERE id=?",(t(17),SECOND))
                c.execute("INSERT INTO tasks VALUES(?, 'succeeded', ?,?,0,?)",(child,t(14),t(18),FIRST))
                q='INSERT INTO events VALUES(?,?,?,?,?,?,?,?,?)'
                add=lambda id,seq,when,kind,body,inp=0,out=0,cache=None: c.execute(
                    q,(id,seq,t(when),'not-emitted-qa',kind,inp,out,cache,json.dumps(body)))
                add(FIRST,6,14,'role_activity',{'role':'quality_gate','status':'running','model':'synthetic-model'})
                add(FIRST,7,17,'tool_call',{'tool':'run','command':SECRET,'exit_code':0})
                add(FIRST,8,21,'role_activity',{'role':'quality_gate','status':'completed','model':'synthetic-model'},67,9,52)
                add(FIRST,9,22,'quality_review',{'passed':True,'subject':'not-emitted-executor','reason':SECRET})
                add(SECOND,1,5,'role_activity',{'role':'assistant','status':'completed','model':'synthetic-model'},13,1,2)
                add(SECOND,2,13,'role_activity',{'role':'quality_gate','status':'running','model':'synthetic-model'})
                add(SECOND,3,17,'role_activity',{'role':'quality_gate','status':'failed','model':'synthetic-model',
                         'summary':'质检只能打开本次交付提供的证据'})
                add(child,1,16,'role_activity',{'role':'executor','status':'completed','model':'synthetic-model'},888888,1,0)
                c.execute('INSERT INTO chat_messages VALUES(?,?,?,?,0,?,?)',
                          (FIRST,'qa-check','tool','role',10,json.dumps({'timestamp':t(17),'tool':{'kind':'run','duration_ms':37,'stdout':SECRET}})))
            obs={'alpha':[{'kind':'retry_sent','at':t(12)},{'kind':'retry_ack','at':t(13)},
                          {'kind':'role_activity','seq':3},{'kind':'role_activity','seq':6},
                          {'kind':'runtime_event','seq':7},{'kind':'quality_review','seq':9},
                          {'kind':'quality_review','seq':9},
                          {'kind':'progress','at':t(10),'recorded':{'input_tokens':22,'metered_events':2}},
                          {'kind':'progress','at':t(20),'recorded':{'input_tokens':89,'metered_events':3}},
                          {'kind':'progress','at':t(22),'recorded':{'input_tokens':89,'metered_events':3}}]}
            ids={'alpha':FIRST,'beta':SECOND}
            whole=audit.rollup(db,ids,'synthetic-model',{},[],audit.stamp(t(24)))
            x=audit.rollup(db,ids,'synthetic-model',obs,[],audit.stamp(t(24)),after={'alpha':5,'beta':1})
            a=x['tasks']['alpha']; b=x['tasks']['beta']
            self.assertEqual(whole['tasks']['alpha']['recorded_usage_total']['metered_events'],4)
            self.assertEqual(a['recorded_usage_total']['input_including_cached'],67)
            self.assertEqual(a['recorded_usage_total']['output'],9)
            self.assertEqual(x['batch']['recorded_usage_total'],a['recorded_usage_total'])
            self.assertEqual(a['receipts_with_duration']['run']['sum_ms'],37)
            self.assertEqual(a['duration_s'],9)
            self.assertEqual(a['attempt']['retry_sent_to_ack_s'],1)
            self.assertEqual(a['wire_capture']['observed_unique_events'],3)
            self.assertEqual(a['wire_capture']['replayed_event_rows'],1)
            self.assertEqual(a['wire_capture']['not_captured_count'],1)
            self.assertEqual(a['wire_capture']['repeated_lifetime_usage_snapshots'],1)
            self.assertEqual(a['qa_verdicts'][0]['reviewer_role'],'quality_gate')
            self.assertEqual(a['qa_verdicts'][0]['subject_role'],'assistant')
            self.assertEqual(len(a['tree']),1)
            self.assertIsNone(a['durable_request_cost_state_counts'])
            self.assertEqual(a['peer_deliveries_observed'],[])
            self.assertEqual(a['older_peer_deliveries_at_collection'][0]['statuses'],['delivered'])
            self.assertIsNone(b['recorded_usage_total'])
            self.assertEqual(b['known_failures'],{'evidence_scope_rejected':1})
            self.assertEqual(b['qa_observation'],'evidence_scope_rejected')
            self.assertEqual(b['duration_s'],4)
            report=json.dumps(x)
            for forbidden in (SECRET,FIRST,SECOND,THIRD,child,'888888','not-emitted-qa'):
                self.assertNotIn(forbidden,report)

    def test_no_attempt_events_is_not_another_completed_run(self):
        with tempfile.TemporaryDirectory() as d:
            db=Path(d)/'polaris.db';seed(db)
            args=(db,{'alpha':FIRST},'synthetic-model',{},[],audit.stamp(t(20)))
            x=audit.rollup(*args,after={'alpha':5})
            a=x['tasks']['alpha']
            self.assertFalse(a['attempt']['has_new_durable_events'])
            self.assertIsNone(a['recorded_usage_total'])
            self.assertIsNone(a['settled_at'])
            self.assertIsNone(x['batch']['wall_s'])
            for invalid in ({'alpha':9},{'alpha':True},{'beta':5},{'alpha':-1}):
                with self.assertRaises(ValueError):
                    audit.rollup(*args,after=invalid)

    def test_normalized_resource_samples_keep_continuity_but_drop_private_metadata(self):
        spec=importlib.util.spec_from_file_location('audit_resources',path.with_name('audit-resources.py'))
        resources=importlib.util.module_from_spec(spec);spec.loader.exec_module(resources)
        ids={}
        p=lambda start,cpu,scope='polaris': {'pid':938141,'ppid':938140,'started':start,'scope':scope,
                       'executable':SECRET,'argv':SECRET,'cpu_s':cpu,'footprint_bytes':4194304}
        row=lambda second,ps: {'time':second,'processes':ps,'server_pid':938140,
                                'files':{'polaris.db':2*second,SECRET:second}}
        raw=[row(1,[p(3589251,1),p(50,3,'shared_antigravity')]),row(2,[p(3589251,2)]),
             row(3,[p(22,1)]),row(4,[p(22,4)])]
        safe=[resources.normalized(x,ids) for x in raw]
        self.assertEqual([x['processes'][0]['pid'] for x in safe],[1,1,2,2])
        self.assertEqual(audit.summarize_resources(raw,1,4),audit.summarize_resources(safe,1,4))
        result=json.dumps(safe)
        for forbidden in (SECRET,'938141','938140','3589251','argv','executable','shared_antigravity'):
            self.assertNotIn(forbidden,result)

    def test_malformed_complete_record_not_silently_skipped(self):
        with tempfile.TemporaryDirectory() as d:
            p=Path(d)/'o'
            p.write_bytes(b'{"hello":1}\n{"partial":')
            self.assertEqual(audit.observed(p),[{'hello':1}])
            p.write_bytes(b'{"broken":\n')
            with self.assertRaises(json.JSONDecodeError):
                audit.observed(p)

if __name__=='__main__':unittest.main()
