"""Local, opt-in checks for observable decisions in named task histories."""
from collections import Counter, defaultdict
from itertools import groupby
from math import ceil
import json
import re
from statistics import median

from audit_metrics import connection_alias, stamp


# Only literal search results need text parsing. Command bodies, replacement
# contents, goals and messages stay in SQLite. Never emit a path or search hit.
DECISIONS = """
SELECT b.agent_id, json_extract(e.value,'$.activity_id') AS activity_id,
       CASE WHEN json_extract(e.value,'$.step.step')='conversation'
                 AND json_extract(e.value,'$.step.action')='autonomous_probe_workspace'
            THEN 'probe' ELSE json_extract(e.value,'$.step.step') END AS operation,
       CASE WHEN json_extract(e.value,'$.step.action')='autonomous_probe_workspace'
                  AND json_valid(json_extract(e.value,'$.observation'))
            THEN json_object(
                'mode',json_extract(e.value,'$.step.mode'),
                'error',json_type(json_extract(e.value,'$.observation'),'$.error') IS NOT NULL,
                'workspace',json_extract(json_extract(e.value,'$.observation'),'$.workspace'),
                'path',json_extract(json_extract(e.value,'$.observation'),'$.path'),
                'start',json_extract(json_extract(e.value,'$.observation'),'$.offset'),
                'next',json_extract(json_extract(e.value,'$.observation'),'$.next_offset'),
                'bytes',length(CAST(json_extract(json_extract(e.value,'$.observation'),'$.text') AS BLOB))
            ) END AS probe,
       json_extract(e.value,'$.decision_profile') AS decision_profile,
       json_extract(e.value,'$.observation') LIKE 'Edit conflict:%' AS conflict,
       json_extract(e.value,'$.step.file') AS file,
       coalesce(json_extract(e.value,'$.step.offset'),0) AS start,
       json_extract(e.value,'$.read_plan.index') AS range_index,
       json_extract(e.value,'$.read_plan.requested') AS requested,
       json_extract(e.value,'$.read_total') AS total,
       length(CAST(json_extract(e.value,'$.observation') AS BLOB)) AS size,
       CASE WHEN json_extract(e.value,'$.step.step')='inspect'
            AND json_extract(e.value,'$.step.pattern') IS NOT NULL
            THEN json_extract(e.value,'$.observation') END AS hits,
       json_extract(e.value,'$.observation') LIKE '(read failed: Invalid UTF-8 byte offset%'
         AS split_utf8,
       coalesce(json_array_length(e.value,'$.step.tasks'),0) AS children,
       (SELECT count(*) FROM json_each(e.value,'$.step.tasks') AS child
        WHERE json_extract(child.value,'$.economy')=1) AS economy,
       length(trim(coalesce(json_extract(e.value,'$.step.shared_context'),'')))>0 AS shared
FROM context_batches b, json_each(b.body,'$[0]') e
WHERE b.task_id=? AND b.stream='executor'
ORDER BY b.agent_id,b.seq,e.key
"""
LOCATION = re.compile(r'^@([0-9]{1,20}) ([^\r\n]*?):[0-9]+:', re.MULTILINE)


def locations(text):
    result = defaultdict(set)
    path = None
    for match in LOCATION.finditer(text or ''):
        path = match[2] or path  # compact inspect omits consecutive equal paths
        if path:
            result[path].add(int(match[1]))
    return result


LOOKUPS = {'read', 'inspect', 'probe'}


def observe_probe(counts, windows, data):
    counts['probes'] += 1
    if not data:
        return
    page = json.loads(data)
    if page['error']:
        counts['probe_errors'] += 1
        return
    if page['mode'] != 'read':
        return
    start, size = page['start'], page['bytes']
    if not isinstance(start, int) or size is None or not page['workspace'] or not page['path']:
        return
    counts['probe_reads'] += 1
    counts['probe_read_bytes'] += size
    counts['probe_partial_reads'] += int(page['next'] is not None)
    windows[page['workspace'], page['path']].append((start, start + size))


def overlap_bytes(windows):
    # A byte read three times contributes two repeat positions. Changes in
    # file content are unknown, so these are coordinates only.
    overlap = 0
    for spans in windows.values():
        end = 0
        for left, right in sorted(spans):
            overlap += max(0, min(end, right) - left)
            end = max(end, right)
    return overlap


def count_decisions(rows):
    counts = Counter()
    windows = defaultdict(list)
    hits, prior, conflict = {}, None, None
    for row in rows:
        operation = row['operation']
        if conflict is not None and conflict == row['file']:
            if operation == 'read':
                counts['rereads_after_conflict'] += 1
            elif operation == 'replace':
                counts['immediate_replace_retries'] += 1
        conflict = None
        index, requested = row['range_index'], row['requested']
        if operation in LOOKUPS and requested is not None and index is not None:
            counts[f'recorded_{operation}_ranges'] += 1
            if index == 0:
                counts[f'{operation}_plans'] += 1
                counts[f'{operation}_ranges_requested'] += requested
                counts[f'grouped_{operation}_plans'] += int(requested > 1)
            if requested > 1:
                counts[f'grouped_{operation}_ranges_executed'] += 1
        if operation == 'read':
            counts['reads'] += 1
            path, start = row['file'], row['start']
            if row['split_utf8']:
                counts['split_utf8'] += 1
            if row['total'] is not None:
                end = start + row['size']
                counts['read_bytes'] += row['size']
                if points := hits.get(path):
                    counts['reads_of_located_files'] += 1
                    counts['starts_at_hit'] += int(start in points)
                    counts['covers_hit'] += int(any(start <= p < end for p in points))
                # Preselected offsets in one plan cannot be a reaction to
                # the preceding range's receipt.
                if not index and prior and prior[0] == path:
                    counts['same_file_after_partial'] += 1
                    counts['starts_at_next_offset'] += int(start == prior[1])
                prior = (path, end) if start < end < row['total'] else None
            else:
                prior = None
            continue
        prior = None
        if operation != 'inspect' or not index:
            hits = {}
        if operation == 'inspect':
            found = locations(row['hits'])
            for path, points in found.items():
                hits.setdefault(path, set()).update(points)
            counts['inspections'] += 1
            counts['inspections_with_byte_hits'] += int(bool(found))
        elif operation == 'probe':
            observe_probe(counts, windows, row['probe'])
        elif operation == 'replace':
            counts['replacements'] += 1
            if row['conflict']:
                counts['replace_conflicts'] += 1
                conflict = row['file']
        elif operation == 'run':
            counts['commands'] += 1
        elif operation == 'recall':
            counts['explicit_recalls'] += 1
        elif operation == 'delegate':
            counts['delegations'] += 1
            counts['shared_context_requests'] += row['shared']
            counts['assignments'] += row['children']
            counts['economy_requests'] += row['economy']
    if windows:
        counts['probe_overlapping_bytes'] = overlap_bytes(windows)
    return dict(counts)


def recall_timelines(db, tasks):
    """Load the public tool and memory timelines once for all requested tasks."""
    if not tasks:
        return {}
    params = ','.join('?' for _ in tasks)
    recalls, tools = defaultdict(list), defaultdict(list)
    for task, role, when in db.execute(f"""
        SELECT json_extract(body,'$.task_id'), json_extract(body,'$.packet.role'),
               json_extract(body,'$.created_at')
        FROM memory_usages WHERE json_extract(body,'$.task_id') IN ({params}) ORDER BY seq
    """, tasks):
        recalls[task, role].append(when)
    for task, agent, message, when in db.execute(f"""
        SELECT task_id, sender_role, id, json_extract(body,'$.timestamp') FROM chat_messages
        WHERE task_id IN ({params}) AND private=0 AND kind='tool' ORDER BY seq
    """, tasks):
        tools[task, agent].append((message, when))
    # Memory receipts identify only a role. Require exactly one such actor.
    return {(task, actor): (recalls[task, role], tools[task, actor])
            for task, role, actor in db.execute(f"""
                SELECT task_id, role, min(id) FROM agent_nodes WHERE task_id IN ({params})
                GROUP BY task_id, role HAVING count(*)=1
            """, tasks)}


def tool_recall_intervals(rows, timeline):
    """Count the gap once per decision and only after its final executed range."""
    if not timeline:
        return None
    record, steps = timeline
    if not steps or not record or not all(record):
        return None
    times = [stamp(t) for t in record]
    if any(a >= b for a, b in zip(times, times[1:])):
        return None
    gaps = []
    turn = consumed = 0
    prior_range = None
    last_tool = None
    for idx, row in enumerate(rows):
        op, message = row['operation'], row['activity_id']
        if not message and idx == len(rows) - 1 and op in {'done', 'deliver', 'reply', 'blocked'}:
            break
        index, requested = row['range_index'], row['requested']
        if index is not None or requested is not None:
            if (op not in LOOKUPS or not isinstance(index, int) or not isinstance(requested, int)
                    or not 0 <= index < requested):
                return None
            if index and prior_range != (op, index - 1, requested):
                return None
        prior_range = (op, index, requested) if index is not None else None
        if not index:
            turn += 1
        if turn >= len(times):
            return None
        if op == 'recall' and not message:
            continue  # A scoped lookup consumes a turn without a public tool receipt.
        if not message or consumed == len(steps):
            return None
        expected, when = steps[consumed]
        if expected != message or not when:
            return None
        tool = stamp(when)
        if not times[turn - 1] < tool < times[turn] or (last_tool is not None and tool <= last_tool):
            return None
        last_tool = tool
        consumed += 1
        gap = round((times[turn] - tool) * 1000, 3)
        if index:
            gaps[-1] = gap
        else:
            gaps.append(gap)
    if turn + 1 != len(times) or consumed != len(steps) or not gaps:
        return None
    gaps.sort()
    return {'samples': len(gaps), 'median': round(median(gaps), 3),
            'p95': gaps[ceil(0.95 * len(gaps)) - 1], 'max': gaps[-1],
            'total': round(sum(gaps), 3), 'over_1s': sum(g > 1000 for g in gaps)}


class GuidanceGroups:
    """Keep comparable segments together without assigning a verdict or bill to a hint."""

    def __init__(self, profiles):
        self.profiles = profiles
        self.groups = {}

    def observe(self, number, work, role, actor_binding, rows, all_counts):
        starts = [i for i, row in enumerate(rows) if row['decision_profile']]
        for start, end in zip(starts, starts[1:] + [len(rows)]):
            selected = json.loads(rows[start]['decision_profile'])
            model, effort = selected['model'], selected['reasoning_effort']
            connection = connection_alias(self.profiles, selected.get('profile_id'))
            if not connection and (model, effort) == actor_binding[:2]:
                connection = actor_binding[2]
            revision = selected.get('revision')
            if revision is not None and not re.fullmatch('[0-9a-f]{16}', revision):
                continue
            group = {'work': work, 'role': role, 'model': model, 'connection': connection,
                     'selected_effort': effort, 'transport': selected['transport'],
                     'preset': selected['preset'], 'guidance': selected['guidance'],
                     'revision': revision}
            key = tuple(group.values())
            if key not in self.groups:
                self.groups[key] = dict(group, case_numbers=[], steps=0, counts=Counter())
            target = self.groups[key]
            if not target['case_numbers'] or target['case_numbers'][-1] != number:
                target['case_numbers'].append(number)
            target['steps'] += end - start
            # Do not credit a prompt with a lookup under a different profile.
            target['counts'].update(all_counts if not start and end == len(rows)
                                    else count_decisions(rows[start:end]))


def decision_summary(db, task, selections, timelines, guidance, number, work):
    result = []
    for actor, rows in groupby(db.execute(DECISIONS, (task,)), key=lambda row: row['agent_id']):
        rows = list(rows)
        counts = count_decisions(rows)
        timing = tool_recall_intervals(rows, timelines.get((task, actor)))
        # Keep the full actor separate from the marked segments. A later
        # receipt cannot establish the configuration for an unmarked step.
        choices = selections.get(actor, set())
        if len(choices) == 1:
            role, model, connection, effort, source = next(iter(choices))
        else:
            roles = {k[0] for k in choices}
            role = next(iter(roles)) if len(roles) == 1 else None
            model = connection = effort = None
            source = 'mixed_bindings' if choices else 'unresolved'
        guidance.observe(number, work, role, (model, effort, connection), rows, counts)
        if not counts and not timing:
            continue
        result.append({'role': role, 'model': model, 'connection': connection,
                       'selected_effort': effort, 'selection_source': source, 'counts': counts})
        if timing:
            result[-1]['tool_to_recall_ms'] = timing
    return result
