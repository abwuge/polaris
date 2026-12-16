#!/usr/bin/env python3
"""Read durable task outcomes, live-side observer tuples and process samples.

No messages, prompts, outputs, paths, provider connection IDs, filenames, or
error text are exported. Task/agent identifiers are only used as join keys.
"""
from collections import Counter, defaultdict
from contextlib import closing
from datetime import datetime
import argparse
import json
import os
from pathlib import Path
import re
import sqlite3
import statistics
from time import time
from uuid import UUID

TASKS = """
WITH RECURSIVE tree(id) AS (
    SELECT id FROM tasks WHERE id=?
    UNION
    SELECT t.id FROM tasks t JOIN tree ON t.owner_task_id=tree.id
)
SELECT id, status, created_at, updated_at, memory_enabled, owner_task_id
FROM tasks WHERE id IN (SELECT id FROM tree) ORDER BY created_at,id
"""
EVENTS = """
SELECT seq,timestamp,agent_id,kind_type,input_tokens,output_tokens,cached_tokens,
 json_extract(kind_json,'$.role'),json_extract(kind_json,'$.status'),
 json_extract(kind_json,'$.model'),json_extract(kind_json,'$.tool'),
 json_extract(kind_json,'$.exit_code'),json_extract(kind_json,'$.error') IS NOT NULL,
 json_extract(kind_json,'$.required'),json_extract(kind_json,'$.passed'),
 COALESCE(json_array_length(kind_json,'$.checks'),0),
 COALESCE(json_array_length(kind_json,'$.evidence'),0),json_extract(kind_json,'$.subject'),
 CASE WHEN kind_type='role_activity' AND json_extract(kind_json,'$.status')='failed'
           AND instr(json_extract(kind_json,'$.summary'),'通过 agy 登录 Google 账号')>0
      THEN 'agent_login_required'
      WHEN ? AND kind_type='role_activity' AND json_extract(kind_json,'$.status')='failed'
           AND json_extract(kind_json,'$.summary')='质检只能打开本次交付提供的证据'
      THEN 'evidence_scope_rejected' END
FROM events WHERE task_id=? AND seq>? ORDER BY seq
"""
RECEIPTS = """
SELECT kind, sender_type, private, seq,
 json_extract(body,'$.timestamp'), json_extract(body,'$.sender.role.task_id'),
 json_extract(body,'$.tool.kind'), json_extract(body,'$.tool.duration_ms'),
 json_extract(body,'$.tool.lines_changed'), COALESCE(json_array_length(body,'$.artifacts'),0),
 (SELECT group_concat(status) FROM chat_deliveries WHERE message_id=chat_messages.id),
 CASE WHEN sender_type='conversation' THEN EXISTS(
    SELECT 1 FROM chat_recipients r
    JOIN context_state c ON c.task_id=chat_messages.task_id AND c.agent_id=r.role AND c.stream='agent-cursors'
    JOIN json_each(c.body,'$.cursors') h
    WHERE r.message_id=chat_messages.id AND h.key LIKE 'guidance:%'
      AND CAST(json_extract(h.value,'$.through') AS INTEGER)>=chat_messages.seq
 ) END
FROM chat_messages WHERE task_id=? AND (kind IN ('tool','delivery') OR sender_type='conversation')
ORDER BY seq
"""
TERMINAL = {'succeeded', 'failed', 'halted', 'aborted'}
ROLES = {'assistant', 'tech_director', 'executor', 'quality_gate', 'reflection'}
TOOL_NAMES = {'inspect', 'read', 'edit', 'replace', 'run', 'delegate', 'recall', 'conversation',
              'list_models', 'generate_image', 'deliver', 'finish', 'other'}

def enum(val, allowed):
    return val if val in allowed else 'other'

def stamp(x):
    return datetime.fromisoformat(x.replace('Z','+00:00')).timestamp()

def delta(a, b):
    return None if a is None or b is None else round(b-a,3)

def observed(path):
    if path is None:
        return []
    # A collector can run during a live append. Reject a malformed complete
    # record, but don't turn a partially written tail into a lost batch.
    with path.open('rb') as f:
        return [json.loads(line) for line in f if line.endswith(b'\n')]

def normalize_usage(tuples):
    cnt=Counter()
    for inputs, outputs, cached in tuples:
        if not (inputs or outputs):
            continue
        cnt['metered_events']+=1
        cnt['input_including_cached']+=inputs
        cnt['output']+=outputs
        if cached is None:
            cnt['input_cache_breakdown_missing']+=inputs
        else:
            cnt['cached_input_known']+=min(max(cached,0),inputs)
        cnt['reported_rows_with_cache']+=cached is not None
    return dict(cnt) if cnt else None

def per_task(db, root, aliases, expected_model, observer, clock, after=None):
    # Child event sequences are independent; no child watermark was supplied.
    scoped = after is not None
    floor = after if scoped else -1
    items = db.execute(TASKS,(root,)).fetchall()
    selected=next((v for v in items if v[0]==root),None)
    if selected is None:
        raise ValueError('task was not found')
    assert selected[1] in TERMINAL or selected[1] in {'pending','running'}, 'unexpected task status'
    origin=stamp(selected[2])
    if scoped:
        if after and not db.execute("SELECT 1 FROM events WHERE task_id=? AND seq=?", (root,after)).fetchone():
            raise ValueError('attempt boundary is not a stored event of this task')
        items=[selected]
        first=db.execute("SELECT timestamp FROM events WHERE task_id=? AND seq>? ORDER BY seq LIMIT 1",
                         (root,floor)).fetchone()
        admitted=min((stamp(r['at']) for r in observer if r.get('kind')=='retry_ack'),default=None)
        first_at=stamp(first[0]) if first else None
        base=admitted if admitted is not None else first_at
        seen_to=[t for t in (admitted,first_at) if t is not None]
        receipt_start=min(seen_to) if seen_to else None
    else:
        base=origin
    stopped=stamp(selected[3]) if selected[1] in TERMINAL and (not scoped or first) else None
    windows=defaultdict(list)
    usages=defaultdict(list)
    verdicts=[]
    tool_calls=Counter(); tool_failures=Counter(); receipt_times=defaultdict(list)
    spans=[]
    ledger=Counter()
    failures=Counter()
    roots=[]
    peer=[]
    peer_snapshot=[]
    catalog_peers=set()
    for ix, (task,st,c,u,enabled, owner) in enumerate(items):
        lookup={r[0]:(r[1],f'{ix}:{n}') for n,r in enumerate(db.execute(
         'SELECT id,role FROM agent_nodes WHERE task_id=? ORDER BY id',(task,)))}
        mcount=None if scoped else db.execute("SELECT count(*) FROM memory_jobs WHERE task_id=? OR id LIKE ?",(task,task+':%')).fetchone()[0]
        for peer_id,status,same in db.execute("""
           SELECT json_extract(p.value,'$.task_id'),json_extract(p.value,'$.status'),
                  json_extract(p.value,'$.same_workspace')
           FROM context_state c JOIN json_each(c.body,'$.project_peers.peers') p
           WHERE c.task_id=? AND c.stream='executor'
        """,(task,)):
            catalog_peers.add((aliases.get(peer_id,'outside_batch'),enum(status,{'running','pending'}),bool(same)))
        if not scoped:
            for state,n in db.execute("SELECT state,count(*) FROM task_request_costs WHERE task_id=? GROUP BY state",(task,)):
                ledger[enum(state,{'billed','sent_or_unknown','held','reserved'})]+=n
        count=0
        for seq,t,agent,kind,inp,out,cached,role,status,model,tool,exit_code,has_error,required,passed,checks,evidence,subject,failure in db.execute(EVENTS,(scoped,task,floor)):
            at=stamp(t); role=enum(role or lookup.get(agent,('other',))[0], ROLES)
            ident=lookup.get(agent,('other','unlisted'))[1]
            count+=1
            if failure:
                failures[failure]+=1
            if kind=='role_activity':
                windows[(role,ident)].append((at,status, model==expected_model))
                if inp or out:
                    usages[role].append((inp,out,cached))
            if kind=='tool_call':
                tool=enum(tool,TOOL_NAMES)
                tool_calls[tool]+=1
                if has_error or (exit_code is not None and exit_code!=0):tool_failures[tool]+=1
                spans.append({'t':delta(base,at),'kind':'tool','tool':tool,'role':role,'error':bool(has_error),
                              'exit_code':exit_code,'required':bool(required)})
            if kind=='quality_review':
                verdicts.append({'t':delta(base,at),'reviewer':ident,'subject':lookup.get(subject,('other','unlisted'))[1],
                                 'passed':bool(passed),'checks':checks,'evidence':evidence})
                if scoped:
                    verdicts[-1].update(reviewer_role=role,subject_role=enum(lookup.get(subject,('other',))[0],ROLES))
        deliveries=[]
        for kind,sender,priv,seq,t,source,tool,dur,lines,artifacts,dstatus,agent_cursor_accepted in db.execute(RECEIPTS,(task,)):
            when=stamp(t)
            at=delta(base,when)
            in_scope=not scoped or (receipt_start is not None and when>=receipt_start)
            if kind=='tool' and in_scope and isinstance(dur,(int,float)):
                receipt_times[enum(tool,TOOL_NAMES)].append(dur)
            elif kind=='delivery' and in_scope:
                deliveries.append({'t':at,'role_type':'role' if sender=='role' else 'other','artifact_count':artifacts})
            elif sender=='conversation':
                row={'t':at,'from':aliases.get(source,'outside_batch'),'to':aliases[root],
                     'private':bool(priv),'statuses':dstatus.split(',') if dstatus else [],
                     'agent_cursor_accepted':bool(agent_cursor_accepted)}
                if in_scope:
                    peer.append(row)
                elif scoped:
                    peer_snapshot.append(row)
        roots.append({'node':ix,'status':st,'memory_enabled':bool(enabled),'created_relative_to_root_s':delta(origin,stamp(c)),
                      'events':count,'memory_jobs':mcount,'deliveries':deliveries})
    phase=[]
    for (role,alias), rows in windows.items():
        status=Counter(v[1] for v in rows)
        phase.append({'role':role,'agent':alias,'starts_or_pulses':status['running'],'failed_events':status['failed'],
                      'completed_events':status['completed'],'model_matches_observed':all(v[2] for v in rows),
                      'first_s':delta(base,rows[0][0]),'last_s':delta(base,rows[-1][0])})
    wire=[r for r in observer if r.get('kind') in (('model_bindings','role_plan') if scoped else ('model_bindings',))]
    bindings=defaultdict(set)
    for r in wire:
        for b in r['models']:
            role=enum(b['role'],ROLES)
            bindings[role].add((b['model']==expected_model,b['effort']=='high',bool(b['pinned_provider'])))
    sent,subscribed=('retry_sent','retry_ack') if scoped else ('request_sent','subscribed')
    stages={key:next((stamp(r['at']) for r in observer if r.get('kind')==kind),None)
            for key,kind in [('request_sent',sent),('subscribed',subscribed)]}
    progress_rows=[r['recorded'] for r in observer if r.get('kind')=='progress'
                   and isinstance(r.get('recorded'),dict)
                   and (not scoped or (base is not None and 'at' in r and stamp(r['at'])>=base))]
    progress_distinct=len({tuple((k,p.get(k)) for k in ('metered_events','input_tokens','output_tokens',
                            'cached_input_tokens','input_tokens_without_cache_breakdown')) for p in progress_rows})
    qa_phases=[r for r in phase if r['role']=='quality_gate']
    qa_state=('verdict_observed' if verdicts else 'login_preflight_failed' if qa_phases and failures['agent_login_required']
              else 'evidence_scope_rejected' if qa_phases and failures['evidence_scope_rejected']
              else 'entered_without_verdict' if qa_phases else 'not_observed')
    db_seqs=db.execute("SELECT seq FROM events WHERE task_id=? AND seq>? ORDER BY seq",(root,floor)).fetchall()
    reads,unique_paths=0,set()
    for task,*_ in items:
        for path,count in db.execute('''
            SELECT json_extract(kind_json,'$.file'),count(*) FROM events
            WHERE task_id=? AND seq>? AND kind_type='tool_call' AND json_extract(kind_json,'$.tool')='read'
            GROUP BY 1''',(task,floor)):
            if path:
                unique_paths.add(path)
                reads+=count
    wire_kinds=('runtime_event','role_activity','quality_review') if scoped else ('runtime_event',)
    seq_rows=[r['seq'] for r in observer if r.get('kind') in wire_kinds
              and (not scoped or (type(r.get('seq')) is int and r['seq']>floor))]
    seqs=set(seq_rows)
    durable={v[0] for v in db_seqs}
    uncovered=durable-seqs
    out={
      'status':selected[1], 'known_failures':dict(failures), 'created_at':selected[2], 'settled_at':selected[3] if stopped is not None else None,
      'request_to_created_s':None if scoped else delta(stages['request_sent'],base),
      'created_to_subscription_s':None if scoped else delta(base,stages['subscribed']),
      'end_to_end_s':delta(stages['request_sent'],stopped),
      'duration_s':delta(base,stopped),'duration_or_so_far_s':delta(base,stopped if stopped is not None else clock),
      'wire_capture':None if not observer else {'durable_root_events':len(db_seqs),'observed_unique_events':len(seqs&durable) if scoped else len(seqs),'not_captured_count':len(uncovered),
                      'replayed_event_rows':len(seq_rows)-len(seqs),
                      'progress_frames':len(progress_rows),'distinct_lifetime_usage_snapshots':progress_distinct,
                      'repeated_lifetime_usage_snapshots':len(progress_rows)-progress_distinct},
      'qa_observation':qa_state, 'provider_context_peak_tokens':None,
      'provider_physical_requests':None,
      'bindings_reported':{a:[{'model_matches':m,'high':h,'pinned_provider':p} for m,h,p in sorted(v)]
                           for a,v in bindings.items()},
      'execution_roles':sorted(phase,key=lambda r:r['first_s']),
      'recorded_usage_by_role':{role:normalize_usage(v) for role,v in usages.items()},
      'recorded_usage_total':normalize_usage([t for v in usages.values() for t in v]),
      'durable_request_cost_state_counts':None if scoped else dict(ledger),
      'structured_tools':dict(tool_calls),'tool_errors':dict(tool_failures),
      'structured_read_targets':{'calls_with_path':reads,'distinct_paths':len(unique_paths)},
      'receipts_with_duration':{k:{'n':len(a),'sum_ms':sum(a),'p50_ms':statistics.median(a)} for k,a in receipt_times.items()},
      'first_tool_s':min((x['t'] for x in spans),default=None),
      'tools':spans,'qa_verdicts':verdicts,'peer_deliveries_observed':peer,
      'latest_peer_directory_in_checkpoint':[{'item':name,'status':status,'same_workspace':same}
                                            for name,status,same in sorted(catalog_peers)],'tree':roots}
    if scoped:
        out['attempt']={'after_event_seq':after,'started_at_unix':base,'has_new_durable_events':bool(first),
                        'start_source':'observer_retry_ack' if admitted is not None else 'first_new_event' if first else None,
                        'retry_sent_to_ack_s':delta(stages['request_sent'],admitted)}
        out['older_peer_deliveries_at_collection']=peer_snapshot
    return out

def summarize_resources(rows, start, stop):
    if not rows or start is None or stop is None:
        return None
    within=[x for x in rows if start<=x['time']<=stop]
    if len(within)<2:
        return None
    scope={'polaris','polaris_webkit'}
    before={}; after={}; MiB=1024**2
    for x in within:
        for p in x['processes']:
            if p['scope'] in scope and 'unavailable_errno' not in p:
                k=(p['pid'],p['started'])
                before.setdefault(k,p);after[k]=p
    elapsed=within[-1]['time']-within[0]['time']
    if elapsed<=0:
        return None
    footprint=[]
    for x in within:
        records=[p for p in x['processes'] if p['scope'] in scope and 'unavailable_errno' not in p]
        if all('footprint_bytes' in p for p in records):
            footprint.append(sum(p['footprint_bytes'] for p in records)/MiB)
    sampled_delta=lambda f:sum(max(0,after[k].get(f,0)-p.get(f,0)) for k,p in before.items())
    return {'seconds_sampled':round(elapsed,3),'samples':len(within),'distinct_processes':len(before),
            'cpu_s':round(sampled_delta('cpu_s'),5),'mean_one_core_pct':round(100*sampled_delta('cpu_s')/elapsed,5),
            'disk_read_B':sampled_delta('read_bytes'),'disk_written_B':sampled_delta('write_bytes'),
            'logical_written_B':sampled_delta('logical_write_bytes'),
            'DB_and_sidecars_length_delta_B':{k:within[-1]['files'][k]-v for k,v in within[0]['files'].items()
                 if k in {'polaris.db','polaris.db-wal','polaris.db-shm','db'} and k in within[-1]['files']},
            'footprint_p50_MiB':round(statistics.median(footprint),3) if footprint else None,
            'footprint_peak_MiB':round(max(footprint),3) if footprint else None}

def rollup(db_path, ids, model, observers, resources, now=None, after=None):
    ids={k:str(UUID(v)) for k,v in ids.items()}
    if not ids or len(set(ids.values()))!=len(ids) or any(not re.fullmatch(r'[a-z0-9_-]{1,40}',k) for k in ids):
        raise ValueError('provide unique IDs with safe labels')
    if after is not None and (after.keys()!=ids.keys() or
                             any(type(v) is not int or not 0<=v<2**63 for v in after.values())):
        raise ValueError('manifest must specify one valid event boundary for each named task')
    aliases={v:k for k,v in ids.items()}
    now=time() if now is None else now
    with closing(sqlite3.connect(db_path.resolve().as_uri()+'?mode=ro',uri=True,timeout=3)) as db:
        db.execute('PRAGMA query_only=ON');db.execute('BEGIN')
        output={k:per_task(db,v,aliases,model,observers.get(k,[]),now,None if after is None else after[k]) for k,v in ids.items()}
    points=[]
    for d in output.values():
        base=d['attempt']['started_at_unix'] if after is not None else stamp(d['created_at'])
        if base is not None:
            points.extend([(base,1),(stamp(d['settled_at']) if d['settled_at'] else now,-1)])
    times=defaultdict(float); active=0; prev=min((v[0] for v in points),default=None)
    for t,x in sorted(points):
        times[active]+=max(0,t-prev);active+=x;prev=t
    start=min((t for t,x in points),default=None);stop=max((t for t,x in points),default=None)
    result={'tasks':output,'batch':{'wall_s':delta(start,stop),
      'peak_concurrent_tasks':max((n for n in times if times[n]>0),default=0),
      'seconds_by_concurrent_tasks':{str(n):round(v,3) for n,v in sorted(times.items()) if v>0},
      'sum_task_wall_s':round(sum(v['duration_or_so_far_s'] or 0 for v in output.values()),3),
      'machine_resources_in_batch_window':summarize_resources(resources,start,stop)},
      'limits':['Usage counts nonzero application settlement rows only; an empty or partial receipt set is not zero spending, and a row need not be one physical model request.',
                'Cached read is a subset of input; the remainder need not be unique input (and may include cache writes). Keep unknown cache breakdown separate.',
                'Provider physical requests and raw context peak are not emitted by this recorder. Never infer them from usage totals.',
                'Progress frames are cumulative snapshots of the same receipt data, never additions to the durable settlement totals.',
                'Bindings report the effective host plan, not independent upstream billing. Runtime pulses are not provider calls.',
                'Multiple structured read calls to one path do not prove duplicate ranges, and shell file reads are not counted.',
                'A peer delivery receipt and cursor advancement prove a local exchange and plugin input, not provider reading or action; no receipt does not prove no peer was visible.',
                'Process counters cover the shared Mac application tree plus attributed WebKit, not per-task CPU or all processes; sampling may miss short-lived workers. Shared Antigravity service excluded.']}
    if after is not None:
        totals=Counter()
        for task in output.values():
            totals.update(task['recorded_usage_total'] or {})
        result['batch']['recorded_usage_total']=dict(totals) if totals else None
        result['limits'].append('Attempt usage and roles include only root events after its supplied sequence. Status, peer state and latest checkpoints are current snapshots; timed tool and delivery rows use the attempt start.')
    return result

def cli():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--data-dir',type=Path,default=Path.home()/'.polaris')
    p.add_argument('--model',required=True)
    p.add_argument('--task',action='append',metavar='LABEL=UUID')
    p.add_argument('--attempt-manifest',type=Path,help='JSON array of slot, task_id, baseline_event_seq')
    source=p.add_mutually_exclusive_group()
    source.add_argument('--observer-dir',type=Path)
    source.add_argument('--observer-log',type=Path,help='attempt observer NDJSON keyed by manifest slot')
    p.add_argument('--resources',type=Path)
    p.add_argument('--out',type=Path)
    args=p.parse_args()
    after=None
    try:
        specs=[x.split('=',1) for x in (args.task or [])]
        ids={k:str(UUID(v)) for k,v in specs}
        if len(ids)!=len(specs):
            p.error('duplicate task label')
        if args.attempt_manifest:
            entries=json.loads(args.attempt_manifest.read_text())
            manifest_ids={r['slot']:str(UUID(r['task_id'])) for r in entries}
            if not manifest_ids or len(manifest_ids)!=len(entries) or (ids and ids!=manifest_ids):
                p.error('attempt manifest labels must be unique and match --task')
            ids=manifest_ids
            after={r['slot']:r['baseline_event_seq'] for r in entries}
        if not ids:
            p.error('provide --task or --attempt-manifest')
        if (args.observer_log and after is None) or (args.observer_dir and after is not None):
            p.error('use --observer-log with an attempt manifest; --observer-dir is for whole tasks')
        if any(not re.fullmatch(r'[a-z0-9_-]{1,40}',k) for k in ids):
            p.error('invalid task label')
    except (OSError,ValueError,TypeError,KeyError,AttributeError):
        p.error('invalid task UUID or unreadable/malformed attempt manifest')
    obs=defaultdict(list)
    if args.observer_log:
        for row in observed(args.observer_log):
            if row.get('slot') in ids:
                obs[row['slot']].append(row)
    elif args.observer_dir:
        for k,v in ids.items():
            folder=args.observer_dir/k
            if (folder/'events.ndjson').is_file():
                admission=json.loads((folder/'admission.json').read_text())
                if str(UUID(admission['task_id']))!=str(UUID(v)):
                    p.error(f'observer does not belong to task label {k}')
                obs[k]=observed(folder/'events.ndjson')
    try:
        result=rollup(args.data_dir/'polaris.db',ids,args.model,obs,observed(args.resources),after=after)
    except ValueError as error:
        p.error(str(error))
    s=json.dumps(result,indent=2)+'\n'
    if not args.out:print(s,end='')
    else:
        os.umask(0o077)
        with args.out.open('x') as f:f.write(s)

if __name__=='__main__':
    cli()
