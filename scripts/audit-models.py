#!/usr/bin/env python3
"""Evaluate models from real Polaris work. Never launches or replays a task."""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from contextlib import closing
from dataclasses import dataclass, field
from datetime import date
import json
import os
from pathlib import Path
import sqlite3
from statistics import median
from uuid import UUID

from audit_decisions import GuidanceGroups, decision_summary, recall_timelines
from audit_metrics import ROLES, TOOL_NAMES, connection_alias, enum, normalize_usage, stamp


# Read only structural event fields. Do not export task identifiers, connection
# IDs, command arguments, paths, summaries, or any private message text.
EVENTS = """
SELECT seq, timestamp, agent_id, kind_type AS kind, input_tokens, output_tokens, cached_tokens,
       COALESCE(json_extract(kind_json,'$.role'), json_extract(kind_json,'$.node.role')) AS role,
       COALESCE(json_extract(kind_json,'$.status'), json_extract(kind_json,'$.node.status')) AS state,
       json_extract(kind_json,'$.model') AS model,
       json_extract(kind_json,'$.node.model_binding') AS binding,
       json_extract(kind_json,'$.model_binding') AS metered_binding,
       json_extract(kind_json,'$.tool') AS tool,
       CASE WHEN json_extract(kind_json,'$.tool') = 'read'
            THEN json_extract(kind_json,'$.file') END AS read_path,
       json_extract(kind_json,'$.error') IS NOT NULL AS error,
       json_extract(kind_json,'$.exit_code') AS code,
       json_extract(kind_json,'$.timeout.seconds') IS NOT NULL AS timed_out,
       json_extract(kind_json,'$.required') AS required,
       json_extract(kind_json,'$.subject') AS subject,
       json_extract(kind_json,'$.passed') AS passed
FROM events WHERE task_id = ? AND kind_type IN
 ('role_activity','agent_changed','tool_call','quality_review','executor_exited')
ORDER BY seq
"""
FINAL = {'succeeded', 'failed', 'cancelled'}
CHECKPOINTS = """
SELECT agent_id, json_extract(body,'$.bound_model.model_id'),
       json_extract(body,'$.bound_model.is_agent'), json_extract(body,'$.prompt.profile')
FROM context_state WHERE task_id=? AND stream='executor'
"""


# Reflection runs independently of the user's role timeline. Its reservations
# are budget bookkeeping. They are never a substitute for a metered receipt.
REFLECTIONS = """
SELECT r.model, r.reasoning_effort, r.input_tokens, r.output_tokens, r.cached_tokens,
       r.duration_ms, r.first_progress_ms, r.session_reused, r.tool_rounds, r.outcome
FROM memory_jobs j JOIN memory_reflection_requests r ON r.job_id=j.id
WHERE j.task_id=? ORDER BY r.seq
"""
REFLECTION_OUTCOMES = {'completed', 'failed', 'timeout', 'context_rejected', 'incomplete', 'running'}


def reflection_summary(rows):
    receipts = [(r['input_tokens'], r['output_tokens'], r['cached_tokens']) for r in rows
                if r['input_tokens'] is not None and r['output_tokens'] is not None]
    outcomes = Counter(enum(r['outcome'], REFLECTION_OUTCOMES) if r['outcome'] else 'unknown'
                       for r in rows)
    timed = [r for r in rows if r['duration_ms'] is not None]
    return {
        'requests': len(rows), 'outcomes': dict(outcomes),
        'missing_receipts': len(rows) - len(receipts),
        'usage': normalize_usage(receipts),
        'timed_requests': len(timed),
        'median_duration_ms': midpoint(r['duration_ms'] for r in timed),
        'median_first_progress_ms': midpoint(r['first_progress_ms'] for r in rows
                                             if r['first_progress_ms'] is not None),
        'session_reused': sum(r['session_reused'] for r in rows),
        'tool_rounds': sum(r['tool_rounds'] for r in rows),
    }


@dataclass
class Attempt:
    role: str
    start: float
    actor: str = field(repr=False)
    end: float | None = None
    first_action: float | None = None
    outcome: str = 'unfinished'
    models: set = field(default_factory=set)
    selections: list = field(default_factory=list)
    fallback_selection: tuple | None = None
    has_node_assignment: bool = False
    usage: list = field(default_factory=list)
    tools: Counter = field(default_factory=Counter)
    errors: Counter = field(default_factory=Counter)
    signals: Counter = field(default_factory=Counter)
    reviews: list = field(default_factory=list)
    task_number: int = 0
    previous_tool: str | None = None
    previous_read: str | None = None
    checkpoint: tuple | None = None

    def observe(self, row, at, snapshot):
        kind = row['kind']
        if kind == 'agent_changed':
            if row['state'] in FINAL:
                self.end = at
                self.outcome = row['state']
            return
        if kind == 'role_activity':
            if row['model']:
                self.models.add(row['model'])
            selection = (row['model'], row['metered_binding'] or snapshot,
                         'receipt' if row['metered_binding'] else 'node')
            self.fallback_selection = selection
            if row['input_tokens'] or row['output_tokens']:
                self.selections.append(selection)
                self.usage.append((row['input_tokens'], row['output_tokens'], row['cached_tokens']))
            if row['state'] == 'failed':
                self.signals['failed_role_events'] += 1
            return
        if self.first_action is None:
            self.first_action = at
        if kind == 'quality_review':
            self.signals['verdicts_issued'] += 1
            return
        if kind != 'tool_call':
            return
        tool = enum(row['tool'], TOOL_NAMES)
        self.tools[tool] += 1
        if row['error'] or row['code'] not in (None, 0):
            self.errors[tool] += 1
            if row['required']:
                self.signals['failed_required_checks'] += 1
        if tool == 'run' and row['timed_out']:
            self.signals['host_timeouts'] += 1
        if tool == 'read' and self.previous_tool in ('read', 'inspect'):
            self.signals['read_after_' + self.previous_tool] += 1
        if tool == 'read' and row['read_path'] and row['read_path'] == self.previous_read:
            self.signals['consecutive_reads_same_path'] += 1
        self.previous_read = row['read_path']
        self.previous_tool = tool


@dataclass
class Delivery:
    """Track the first approved root delivery, even if applying it spans attempts."""
    root: str | None = None
    first_tool: float | None = None
    first_verdict: bool | None = None
    accepted: float | None = None
    delivered: float | None = None
    repeat_reviews: int = 0
    tools: int = 0
    usage: list = field(default_factory=list)
    followups: list[float] = field(default_factory=list)

    def observe(self, row, at):
        if self.delivered is not None:
            return
        if row['role'] == 'assistant' and row['agent_id']:
            self.root = row['agent_id']
        if not self.root:
            return
        if row['kind'] == 'tool_call' and row['agent_id'] == self.root and self.first_tool is None:
            self.first_tool = at
        if row['kind'] == 'quality_review' and row['subject'] == self.root:
            if self.first_verdict is None:
                self.first_verdict = bool(row['passed'])
            if self.accepted is not None:
                self.repeat_reviews += 1
            elif row['passed']:
                self.accepted = at
            return
        if row['agent_id'] == self.root and row['kind'] == 'agent_changed' and row['state'] == 'succeeded':
            self.delivered = at
        if self.accepted is None:
            return
        if row['kind'] == 'role_activity':
            self.usage.append((row['input_tokens'], row['output_tokens'], row['cached_tokens']))
        if row['kind'] == 'tool_call':
            self.tools += 1

    def timeline(self, created):
        # Wall time includes admission, checkout and gaps between attempts.
        # Stop at the first follow-up rather than charging a later request.
        start = stamp(created)
        first_new = min((t for t in self.followups if t >= start), default=float('inf'))
        return {
            phase: round(at - start, 3) for phase, at in (
                ('first_root_tool', self.first_tool),
                ('first_qa_pass', self.accepted),
                ('first_delivery', self.delivered),
            ) if at is not None and start <= at < first_new
        }

    def changed_request(self, end):
        return any(self.accepted <= t <= end for t in self.followups)

    def pending_integration(self, db, task):
        # A root can report 'failed' after passing QA while Git waits for
        # authorization. Never parse or export stderr, paths or the summary.
        row = db.execute("""
            SELECT json_extract(pending_integration_json,'$.requires_user'),
                   json_extract(pending_integration_json,'$.queued_at'),
                   json_extract(pending_integration_json,'$.role_id')
            FROM task_worktrees WHERE task_id=? AND status='active'
                AND pending_integration_json IS NOT NULL""", (task,)).fetchone()
        if row is None:
            return None
        manual, queued, role = row
        result = {'retry': {1: 'manual', 0: 'automatic'}.get(manual, 'unknown')}
        if queued and role == self.root and self.accepted is not None and self.delivered is None:
            end = stamp(queued)
            if end >= self.accepted and not self.changed_request(end):
                result['first_pass_to_queue_s'] = round(end - self.accepted, 3)
        return result

    def summary(self):
        if self.accepted is None or self.delivered is None or self.delivered < self.accepted:
            return None
        if self.changed_request(self.delivered):
            # Later instructions may have changed the deliverable itself.
            return {'new_request': True}
        return {'new_request': False, 'wall_s': round(self.delivered - self.accepted, 3),
                'additional_reviews': self.repeat_reviews, 'tools': self.tools,
                'settled_usage': normalize_usage(self.usage)}


def attempts(rows, checkpoints, delivery):
    """One agent can return to work hours later. Waiting for its QA is in scope."""
    runs = []
    active = {}
    latest = {}
    snapshots = {}
    assigned = set()
    for row in rows:
        agent, kind, at = row['agent_id'], row['kind'], stamp(row['timestamp'])
        delivery.observe(row, at)
        if kind == 'quality_review' and row['subject'] in active:
            active[row['subject']].reviews.append(bool(row['passed']))
        if not agent:
            continue
        if kind == 'agent_changed':
            snapshots[agent] = row['binding']
            if row['binding']:
                assigned.add(agent)
        if agent not in active:
            if kind != 'role_activity' and not (kind == 'agent_changed' and row['state'] == 'running'):
                continue
            active[agent] = Attempt(enum(row['role'], ROLES), at, agent)
            runs.append((agent, active[agent]))
            latest[agent] = active[agent]
        current = active[agent]
        current.observe(row, at, snapshots.get(agent))
        if current.end is not None:
            del active[agent]
    # A checkpoint is a snapshot, not a history of prompt or model changes.
    # Attribute it only to the latest matching attempt of that agent.
    for agent, model, native, preset in checkpoints:
        run = latest.get(agent)
        if run and preset and native is not None and run.models == {model}:
            run.checkpoint = ('agent' if native else 'api', preset)
    for agent, run in runs:
        run.has_node_assignment = agent in assigned
    return [run for _, run in runs if run.models]


def resolve(selection, run, plan, profiles):
    """Keep the selection that applied at the time of each usage event."""
    model, data, source = selection
    if data:
        bound = json.loads(data)
        if model == bound.get('model_override') and bound.get('profile_id'):
            return (model, connection_alias(profiles, bound['profile_id']), bound.get('reasoning_effort'), source)
    # A later assignment may have replaced an unknown connection. Never
    # retroactively attach that assignment, or the latest plan, to earlier work.
    selected = plan.get(run.role) or {}
    if not data and not run.has_node_assignment and selected.get('model_override') == model:
        effort = selected.get('reasoning_effort') or plan.get('reasoning_effort')
        return model, connection_alias(profiles, selected.get('profile_id')), effort, 'plan'
    return model, None, None, 'unresolved'


def binding(run, selections):
    if len(run.models) != 1:
        return None, None, None, 'mixed_models'
    model, = run.models
    if len(set(selections)) == 1:
        return selections[0]
    return model, None, None, 'mixed_bindings'


def cost_by_selection(samples):
    return [
        {'model': model, 'connection': profile, 'selected_effort': effort,
         'selection_source': source, 'usage': normalize_usage(values)}
        for (model, profile, effort, source), values in samples.items()
    ]


def midpoint(values):
    sample = list(values)
    return round(median(sample), 3) if sample else None


def reduce_group(key, runs):
    source, role, model, connection, effort, attribution = key
    tools, errors, signals = Counter(), Counter(), Counter()
    for run in runs:
        tools.update(run.tools)
        errors.update(run.errors)
        signals.update(run.signals)
    finished = [r for r in runs if r.end is not None and r.end >= r.start]
    reviewed = [r for r in runs if r.reviews]
    first_reviews = {}
    for run in reviewed:
        first_reviews.setdefault(run.task_number, run.reviews[0])
    checkpoints = Counter(r.checkpoint for r in runs if r.checkpoint)
    return {
        'work': source, 'role': role, 'model': model, 'connection': connection,
        'selected_effort': effort, 'selection_source': attribution,
        'latest_checkpoints': [
            {'transport': transport, 'preset': preset, 'count': count}
            for (transport, preset), count in sorted(checkpoints.items())
        ],
        'tasks': len({r.task_number for r in runs}),
        'tasks_with_reviews': len(first_reviews), 'tasks_first_review_passed': sum(first_reviews.values()),
        'attempts': len(runs), 'outcomes': dict(Counter(r.outcome for r in runs)),
        'finished_duration_samples': len(finished),
        'median_elapsed_s': midpoint(r.end - r.start for r in finished),
        'median_first_action_s': midpoint(r.first_action - r.start for r in finished
                                          if r.first_action is not None and r.first_action >= r.start),
        'tools': dict(tools), 'failed_tools': dict(errors), 'behavior': dict(signals),
        'reviewed_attempts': len(reviewed),
        'first_review_passed': sum(r.reviews[0] for r in reviewed),
        'rejected_reviews': sum(r.reviews.count(False) for r in reviewed),
        'attempts_with_usage': sum(bool(r.usage) for r in runs),
        'usage': normalize_usage(row for run in runs for row in run.usage),
    }


def report(path, *, workspace=None, task_ids=(), since=None, decisions=False):
    if decisions and not task_ids:
        raise ValueError('--decisions requires at least one --task.')
    if bool(workspace) == bool(task_ids):
        raise ValueError('Select a workspace or explicit tasks.')
    grouped = defaultdict(list)
    mixed = defaultdict(lambda: defaultdict(list))
    background = defaultdict(list)
    cases = []
    with closing(sqlite3.connect(path.resolve().as_uri() + '?mode=ro', uri=True)) as db:
        db.row_factory = sqlite3.Row
        db.execute('PRAGMA query_only = ON')
        db.execute('BEGIN')
        # Stable within this snapshot, including two connections of the same protocol.
        profiles = {p['id']: f"{p['protocol']}#{n}" for n, p in enumerate(db.execute(
            'SELECT id, protocol FROM providers ORDER BY created_at, id'), 1)}
        if task_ids:
            ids = list(dict.fromkeys(task_ids))
            where = 'id IN (' + ','.join('?' for _ in ids) + ')'
            args = ids.copy()
        else:
            where = 'workspace = ?'
            args = [str(Path(workspace).resolve())]
        if since:
            where += ' AND created_at >= ?'
            args.append(since.isoformat())
        rows = db.execute('SELECT id, autonomous, status, created_at, model_plan_json FROM tasks WHERE ' + where
                          + ' ORDER BY created_at, id', args)
        selected = list(rows)
        if task_ids and len(selected) != len(set(task_ids)):
            raise ValueError('An explicitly selected task is missing or outside the date range.')
        if task_ids:
            positions = {task: i for i, task in enumerate(ids)}
            selected.sort(key=lambda t: positions[t['id']])
        guidance = GuidanceGroups(profiles)
        timelines = recall_timelines(db, ids) if decisions else {}
        for number, task in enumerate(selected, 1):
            plan = json.loads(task['model_plan_json'] or '{}') or {}
            source = 'autonomous' if task['autonomous'] else 'direct'
            reflection = list(db.execute(REFLECTIONS, (task['id'],)))
            for row in reflection:
                background[(source, row['model'], row['reasoning_effort'])].append(row)
            delivery = Delivery()
            runs = attempts(db.execute(EVENTS, (task['id'],)), db.execute(CHECKPOINTS, (task['id'],)), delivery)
            actors = defaultdict(set)
            for run in runs:
                run.task_number = number
                choices = [resolve(s, run, plan, profiles)
                           for s in (run.selections or [run.fallback_selection])]
                key = (source, run.role, *binding(run, choices))
                grouped[key].append(run)
                if decisions:
                    actors[run.actor].add(key[1:])
                if key[-1] in ('mixed_models', 'mixed_bindings'):
                    for choice, usage in zip(choices, run.usage):
                        mixed[key][choice].append(usage)
            if task_ids:
                requests = db.execute("""SELECT json_extract(body,'$.timestamp') FROM chat_messages
                    WHERE task_id=? AND sender_type IN ('user','conversation')""", (task['id'],))
                delivery.followups = [stamp(t) for t, in requests if t]
                roots = [r for r in runs if r.role == 'assistant']
                completed = [r for r in roots if r.end is not None and r.end >= r.start]
                cases.append({
                    'case': number, 'work': source, 'status': task['status'],
                    'root_models': sorted({model for r in roots for model in r.models}),
                    'root_attempts': len(roots),
                    'finished_root_s': round(sum(r.end - r.start for r in completed), 3) if completed else None,
                    'first_root_review_passed': delivery.first_verdict,
                    'from_creation_s': delivery.timeline(task['created_at']),
                    'post_approval': delivery.summary(),
                    'reflection': reflection_summary(reflection),
                    'usage': normalize_usage(row for r in runs for row in r.usage),
                })
                if task['status'] == 'halted' and (wait := delivery.pending_integration(db, task['id'])):
                    cases[-1]['integration_wait'] = wait
                if decisions:
                    cases[-1]['decisions'] = decision_summary(
                        db, task['id'], actors, timelines, guidance, number, source)
    groups = []
    for key, runs in grouped.items():
        group = reduce_group(key, runs)
        if key in mixed:
            group['usage_breakdown'] = cost_by_selection(mixed[key])
        groups.append(group)
    groups.sort(key=lambda row: tuple(row[k] or '' for k in (
        'work', 'role', 'model', 'connection', 'selected_effort', 'selection_source')))
    reflections = [{'work': source, 'model': model, 'effort': effort, **reflection_summary(rows)}
                   for (source, model, effort), rows in background.items()]
    result = {'tasks': len(selected), 'groups': groups, 'cases': cases, 'reflections': reflections}
    if decisions:
        result['guidance_groups'] = list(guidance.groups.values())
    return result


def display(result):
    for case in result['cases']:
        delay = case['post_approval']
        approval = '—'
        if delay:
            approval = 'new request' if delay['new_request'] else (
                f"{delay['wall_s']}s, {delay['additional_reviews']} more reviews, {delay['tools']} tools")
        if wait := case.get('integration_wait'):
            approval = f"Git integration pending ({wait['retry']} retry)"
            if 'first_pass_to_queue_s' in wait:
                approval += f", {wait['first_pass_to_queue_s']}s to queue"
        print(f"#{case['case']}  {case['status']}  root attempts {case['root_attempts']}  "
              f"finished root seconds {case['finished_root_s']}  after first QA pass {approval}")
        if timeline := case['from_creation_s']:
            print('  from creation (s)', ' '.join(f'{k}={v}' for k, v in timeline.items()))
        for entry in case.get('decisions', ()):
            label = entry['model'] or entry['selection_source']
            print(' ', entry['role'] or '—', label, entry['selected_effort'] or '—',
                  ' '.join(f'{k}={v}' for k, v in entry['counts'].items()))
            if timing := entry.get('tool_to_recall_ms'):
                print('   tool → recall (ms)', ' '.join(f'{k}={v}' for k, v in timing.items()))
    print('Work  Role  Connection  Model  Selected effort/source  Finished/Total  '
          'Median(s)  First QA (tasks)  Known uncached/Cached/Unknown/Output  Tool errors/Uses')
    for g in result['groups']:
        measured = g['usage']
        tokens = '—'
        if measured:
            tokens = '/'.join(str(measured.get(k, 0)) if key_known else '—' for k, key_known in (
                ('uncached_input_known', measured['reported_rows_with_cache']),
                ('cached_input_known', measured['reported_rows_with_cache']),
                ('input_cache_breakdown_missing', True), ('output', True)))
        sample = f"{g['finished_duration_samples']}/{g['attempts']}"
        qa = f"{g['tasks_first_review_passed']}/{g['tasks_with_reviews']}" if g['tasks_with_reviews'] else '—'
        tools = f"{sum(g['failed_tools'].values())}/{sum(g['tools'].values())}"
        print(g['work'], g['role'], g['connection'] or '—', g['model'] or '(mixed)',
              f"{g['selected_effort'] or '—'}/{g['selection_source']}", sample,
              g['median_elapsed_s'] if g['median_elapsed_s'] is not None else '—', qa, tokens, tools, sep='  ')
    if result.get('guidance_groups'):
        print('Host guidance  Work  Role  Connection  Model  Effort  Transport  Preset  Scope  Revision  Cases  Steps')
        for row in result['guidance_groups']:
            print(' ', *(row[k] or '—' for k in ('work', 'role', 'connection', 'model', 'selected_effort',
                                                   'transport', 'preset', 'guidance', 'revision')),
                  ','.join(map(str, row['case_numbers'])), row['steps'], sep='  ')
            print('   ', ' '.join(f'{k}={v}' for k, v in row['counts'].items()))
    if result['reflections']:
        print('Background reflection  Work  Model  Effort  Receipts/Requests  Timeouts  Median(ms)  Known uncached/Output')
        for row in result['reflections']:
            usage = row['usage'] or {}
            print('reflection', row['work'], row['model'] or '—', row['effort'] or '—',
                  f"{row['requests'] - row['missing_receipts']}/{row['requests']}",
                  row['outcomes'].get('timeout', 0),
                  row['median_duration_ms'] if row['median_duration_ms'] is not None else '—',
                  f"{usage.get('uncached_input_known', '—')}/{usage.get('output', '—')}", sep='  ')
    print('Only recorded usage is included. A selection is not a wire trace. '
          'Workloads and unreviewed outcomes are not interchangeable.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--data-dir', type=Path, default=Path(os.getenv('POLARIS_HOME') or Path.home()/'.polaris'))
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument('--workspace', type=Path, help='Default: current directory')
    scope.add_argument('--task', dest='tasks', action='append', type=UUID, help='Exact task UUID, repeatable')
    parser.add_argument('--since', type=date.fromisoformat, help='Tasks created on or after YYYY-MM-DD (UTC)')
    parser.add_argument('--decisions', action='store_true',
                        help='Inspect recorded guidance, tool choices and callback intervals for --task only')
    parser.add_argument('--json', action='store_true')
    args = parser.parse_args()
    ids = [str(v) for v in args.tasks or ()]
    try:
        result = report(args.data_dir/'polaris.db', workspace=None if ids else args.workspace or Path.cwd(),
                        task_ids=ids, since=args.since, decisions=args.decisions)
    except (ValueError, sqlite3.Error) as error:
        parser.error(str(error))
    if args.json:
        print(json.dumps(result, indent=2, ensure_ascii=False))
    else:
        display(result)


if __name__ == '__main__':
    main()
