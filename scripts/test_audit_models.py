"""Model-audit coverage with structural events only."""
from contextlib import closing
from datetime import date, datetime, timedelta, timezone
import importlib.util
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest

from audit_metrics import normalize_usage

spec = importlib.util.spec_from_file_location("audit_models", Path(__file__).with_name("audit-models.py"))
audit = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = audit
spec.loader.exec_module(audit)
PRIVATE = "this-must-never-leave-the-db"
MODEL = "future-vendor/worker-XL-2"
BASE = datetime(2026, 12, 10, tzinfo=timezone.utc)


class EvaluationTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.file = self.root / 'results #1.db'
        self.db = sqlite3.connect(self.file, isolation_level=None)
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE providers(id, protocol, created_at);
            CREATE TABLE tasks(id, workspace, autonomous, created_at, model_plan_json, status);
            CREATE TABLE task_worktrees(task_id, status, pending_integration_json);
            CREATE TABLE chat_messages(task_id, sender_type, body, sender_role, kind, private,
                                       seq INTEGER PRIMARY KEY, id);
            CREATE TABLE agent_nodes(task_id, id, role);
            CREATE TABLE memory_usages(seq INTEGER PRIMARY KEY, body);
            CREATE TABLE events(task_id, seq, timestamp, agent_id, kind_type,
                                input_tokens, output_tokens, cached_tokens, kind_json);
            CREATE TABLE context_state(task_id, agent_id, stream, body);
            CREATE TABLE context_batches(task_id, agent_id, stream, seq, body);
            CREATE TABLE memory_jobs(id, task_id);
            CREATE TABLE memory_reflection_requests(seq INTEGER PRIMARY KEY, job_id, reserved_tokens,
              model, reasoning_effort, input_tokens, output_tokens, cached_tokens, duration_ms,
              first_progress_ms, session_reused, tool_rounds, outcome);
        """)
        self.seq = 0
        self.db.executemany("INSERT INTO providers VALUES(?,?,?)",
                            [(PRIVATE, 'connector', 1), (PRIVATE + '2', 'connector', 2)])
        self.add_task('one')
        self.add_task('two', other=True)

    def add_task(self, task, *, other=False, autonomous=False):
        plan = {'assistant': {'profile_id': PRIVATE, 'model_override': MODEL},
                'reasoning_effort': 'custom-medium'}
        path = self.root / 'other' if other else self.root
        self.db.execute("INSERT INTO tasks VALUES(?,?,?,?,?,'succeeded')",
                        (task, str(path), int(autonomous), BASE.isoformat(), json.dumps(plan)))

    def record(self, at, kind, *, agent='a', role='assistant', task='one',
               usage=(0, 0, None), **fields):
        self.seq += 1
        if kind == 'agent_changed':
            fields = {'node': {'role': role, 'instruction': PRIVATE, **fields}}
        if kind == 'role_activity':
            fields = {'role': role, 'status': 'completed', 'model': MODEL, 'summary': PRIVATE, **fields}
        self.db.execute("INSERT INTO events VALUES(?,?,?,?,?,?,?,?,?)", (
            task, self.seq, (BASE + timedelta(seconds=at)).isoformat(), agent, kind,
            *usage, json.dumps(fields)))

    def report(self):
        result = audit.report(self.file, workspace=self.root)
        self.assertNotIn(PRIVATE, json.dumps(result))
        self.assertNotIn(str(self.root), json.dumps(result))
        return result['groups']

    def test_actual_model_and_distinct_reviewer_with_rework(self):
        self.record(1, 'agent_changed', status='running')
        self.record(2, 'role_activity', status='running')
        self.record(3, 'role_activity', usage=(80, 11, 61))
        self.record(4, 'tool_call', tool='inspect')
        self.record(5, 'tool_call', tool='read', file=PRIVATE)
        self.record(6, 'agent_changed', status='waiting')
        reviewer = {'agent': 'b', 'role': 'quality_gate'}
        bound = {'model_override': MODEL, 'profile_id': PRIVATE + '2', 'reasoning_effort': 'adaptive'}
        self.record(7, 'agent_changed', status='running', model_binding=bound, **reviewer)
        self.record(8, 'role_activity', usage=(100, 7, None), **reviewer)
        self.record(9, 'quality_review', agent='b', passed=False, subject='a')
        self.record(10, 'agent_changed', status='running', model_binding=bound, **reviewer)
        self.record(11, 'agent_changed', status='running')
        self.record(12, 'role_activity', usage=(20, 4, None))
        self.record(13, 'tool_call', tool='run', required=True, error=PRIVATE, exit_code=-2,
                    timeout={'seconds': 30, 'shell_exit': None})
        self.record(14, 'role_activity', usage=(12, 1, None), **reviewer)
        self.record(15, 'quality_review', agent='b', passed=True, subject='a')
        self.record(16, 'agent_changed', status='succeeded', **reviewer)
        self.record(17, 'agent_changed', status='succeeded')
        self.db.execute('INSERT INTO context_state VALUES(?,?,?,?)', ('one', 'a', 'executor', json.dumps({
            'goal_text': PRIVATE, 'prompt': {'profile': 'generic'},
            'bound_model': {'model_id': MODEL, 'is_agent': True}})))
        root, qa = self.report()
        self.assertEqual((root['attempts'], root['first_review_passed'], root['reviewed_attempts']), (1, 0, 1))
        self.assertEqual(root['rejected_reviews'], 1)
        self.assertEqual((root['median_elapsed_s'], root['median_first_action_s']), (16, 3))
        self.assertEqual((root['model'], root['connection'], root['selected_effort']),
                         (MODEL, 'connector#1', 'custom-medium'))
        self.assertEqual(root['latest_checkpoints'], [{'transport': 'agent', 'preset': 'generic', 'count': 1}])
        self.assertEqual(qa['reviewed_attempts'], 0)
        self.assertEqual(qa['behavior']['verdicts_issued'], 2)
        self.assertEqual((qa['connection'], qa['selected_effort'], qa['selection_source']),
                         ('connector#2', 'adaptive', 'node'))
        self.assertEqual(root['usage']['uncached_input_known'], 19)
        self.assertEqual(root['usage']['input_cache_breakdown_missing'], 20)
        self.assertEqual(root['usage']['output'], 15)
        self.assertNotIn('uncached_input_known', qa['usage'])
        self.assertEqual(root['failed_tools'], {'run': 1})
        self.assertEqual(root['behavior'], {'read_after_inspect': 1, 'host_timeouts': 1, 'failed_required_checks': 1})

    def test_role_reuse_excludes_idle_gaps_and_unfinished_durations(self):
        for offset in (0, 120, 400):
            self.record(offset, 'agent_changed', status='running')
            self.record(offset + 1, 'role_activity', status='running')
            self.record(offset + 2, 'tool_call', tool='read')
            if offset != 400:
                self.record(offset + 3, 'role_activity', usage=(40, 9, 21))
                self.record(offset + 4, 'agent_changed', status='succeeded')
        group, = self.report()
        self.assertEqual(group['median_elapsed_s'], 4)
        self.assertEqual(group['outcomes'], {'succeeded': 2, 'unfinished': 1})
        self.assertEqual((group['attempts'], group['attempts_with_usage']), (3, 2))
        self.assertNotIn('read_after_read', group['behavior'])
        self.assertEqual(group['usage']['input_including_cached'], 80)
        self.assertEqual(group['reviewed_attempts'], 0)

    def test_switches_and_unknown_bindings_do_not_inherit_the_current_plan(self):
        self.record(0, 'role_activity')
        self.record(1, 'role_activity', model='other-model', usage=(100, 10, 99))
        self.record(2, 'agent_changed', status='succeeded')
        self.record(3, 'role_activity', model='next-model', status='failed')
        self.record(4, 'agent_changed', status='failed')
        a, b = self.report()
        self.assertIsNone(a['model'])
        self.assertEqual(a['selection_source'], 'mixed_models')
        self.assertEqual(b['model'], 'next-model')
        self.assertIsNone(b['selected_effort'])
        self.assertIsNone(b['connection'])
        self.assertIsNone(b['usage'])

    def test_metered_binding_wins_even_if_the_node_updates_after_a_call(self):
        stale = {'model_override': MODEL, 'profile_id': PRIVATE, 'reasoning_effort': 'high'}
        actual = {'model_override': MODEL, 'profile_id': PRIVATE + '2', 'reasoning_effort': 'low'}
        self.record(0, 'agent_changed', status='running', model_binding=stale)
        self.record(1, 'role_activity', usage=(30, 3, 5), model_binding=actual)
        self.record(2, 'agent_changed', status='succeeded', model_binding=stale)
        group, = self.report()
        self.assertEqual((group['selection_source'], group['connection'], group['selected_effort']),
                         ('receipt', 'connector#2', 'low'))

    def test_deleted_connections_stay_distinct_and_anonymous_across_receipts_and_plans(self):
        self.db.execute('DELETE FROM providers')
        for at, connection in enumerate((PRIVATE, PRIVATE + '2', PRIVATE)):
            binding = {'model_override': MODEL, 'profile_id': connection, 'reasoning_effort': 'high'}
            self.record(at, 'role_activity', usage=(10, 3, 2), model_binding=binding)
        self.record(3, 'agent_changed', status='succeeded')
        self.record(4, 'role_activity', usage=(5, 2, None))
        groups = {group['selection_source']: group for group in self.report()}
        self.assertIn('mixed_bindings', groups)
        breakdown = groups['mixed_bindings']['usage_breakdown']
        self.assertEqual([(item['connection'], item['usage']['input_including_cached'])
                          for item in breakdown], [('retired#1', 20), ('retired#2', 10)])
        self.assertEqual(groups['plan']['connection'], 'retired#1')

    def test_later_same_name_binding_cannot_claim_prior_costs(self):
        bound = {'model_override': MODEL, 'profile_id': PRIVATE + '2', 'reasoning_effort': 'high'}
        self.record(0, 'agent_changed', status='running')
        self.record(1, 'role_activity', usage=(10, 1, None))
        self.record(2, 'agent_changed', status='succeeded')
        self.record(3, 'agent_changed', status='running')
        self.record(4, 'role_activity', usage=(20, 2, None))
        self.record(5, 'agent_changed', status='running', model_binding=bound)
        self.record(6, 'role_activity', usage=(30, 3, 1))
        self.record(7, 'agent_changed', status='succeeded', model_binding=bound)
        by_source = {g['selection_source']: g for g in self.report()}
        self.assertIsNone(by_source['unresolved']['connection'])
        mixed = by_source['mixed_bindings']
        self.assertIsNone(mixed['connection'])
        self.assertEqual(mixed['usage']['input_including_cached'], 50)
        self.assertEqual([(b['connection'], b['usage']['input_including_cached'])
                          for b in mixed['usage_breakdown']], [(None, 20), ('connector#2', 30)])

    def test_workspace_time_filter_and_explicit_tasks_are_read_only(self):
        self.record(0, 'role_activity', task='two', usage=(15, 2, 3))
        self.assertFalse(self.report())
        self.add_task('three', autonomous=True)
        self.record(1, 'role_activity', task='three')
        self.assertEqual(self.report()[0]['work'], 'autonomous')
        result = audit.report(self.file, task_ids=['two', 'two'])
        self.assertEqual(result['tasks'], 1)
        self.assertEqual(result['groups'][0]['usage']['input_including_cached'], 15)
        self.assertFalse(audit.report(self.file, workspace=self.root, since=date(2026, 12, 11))['groups'])
        with self.assertRaises(ValueError):
            audit.report(self.file, task_ids=['missing'])
        missing = self.root / 'missing.db'
        with self.assertRaises(sqlite3.OperationalError):
            audit.report(missing, workspace=self.root)
        self.assertFalse(missing.exists())
        with closing(sqlite3.connect(self.file)) as db:
            self.assertEqual(db.execute('SELECT count(*) FROM events').fetchone()[0], 2)

    def test_pending_integration_is_distinct_from_a_rejected_review_or_a_delivery(self):
        self.record(0, 'agent_changed', status='running')
        self.record(1, 'role_activity', usage=(40, 1, 8))
        self.record(2, 'quality_review', agent='qa', subject='a', passed=True)
        self.record(63, 'agent_changed', status='failed')
        self.db.execute("UPDATE tasks SET status='halted' WHERE id='one'")
        pending = {'requires_user': True, 'role_id': 'a', 'detail': PRIVATE, 'summary': PRIVATE,
                   'queued_at': (BASE + timedelta(seconds=62.25)).isoformat()}
        self.db.execute("INSERT INTO task_worktrees VALUES('one','active',?)", (json.dumps(pending),))

        def current():
            case = audit.report(self.file, task_ids=['one'])['cases'][0]
            self.assertNotIn(PRIVATE, json.dumps(case))
            self.assertTrue(case['first_root_review_passed'])
            self.assertIsNone(case['post_approval'])
            return case.get('integration_wait')

        self.assertEqual(current(), {'retry': 'manual', 'first_pass_to_queue_s': 60.25})
        self.db.execute("UPDATE task_worktrees SET pending_integration_json=json_set("
                        "pending_integration_json,'$.requires_user',0)")
        self.db.execute("INSERT INTO chat_messages(task_id,sender_type,body) VALUES('one','user',?)",
                        (json.dumps({'timestamp': (BASE + timedelta(seconds=6)).isoformat()}),))
        self.assertEqual(current(), {'retry': 'automatic'})
        self.db.execute("UPDATE task_worktrees SET status='integrated'")
        self.assertIsNone(current())

    def test_post_approval_crosses_attempt_boundary_and_excludes_new_requests(self):
        self.record(0, 'agent_changed', status='running')
        self.record(1, 'role_activity', usage=(40, 1, 8))
        self.record(2, 'quality_review', agent='qa', subject='a', passed=True)
        self.record(3, 'agent_changed', status='failed')
        self.record(50, 'agent_changed', status='running')
        self.record(51, 'tool_call', tool='read', file=PRIVATE)
        self.record(52, 'tool_call', tool='read', file=PRIVATE)
        self.record(53, 'role_activity', usage=(100, 2, None))
        self.record(54, 'quality_review', agent='qa', subject='a', passed=True)
        self.record(55, 'agent_changed', status='succeeded')
        result = audit.report(self.file, task_ids=['two', 'one', 'two'])
        self.assertNotIn(PRIVATE, json.dumps(result))
        self.assertEqual([c['root_attempts'] for c in result['cases']], [0, 2])
        case = result['cases'][1]
        self.assertEqual(case['finished_root_s'], 8)
        self.assertEqual(case['from_creation_s'], {
            'first_root_tool': 51, 'first_qa_pass': 2, 'first_delivery': 55,
        })
        self.assertTrue(case['first_root_review_passed'])
        self.assertEqual(case['usage']['input_including_cached'], 140)
        tail = case['post_approval']
        self.assertEqual((tail['wall_s'], tail['additional_reviews'], tail['tools']), (53, 1, 2))
        self.assertEqual(tail['settled_usage']['input_including_cached'], 100)
        group, = result['groups']
        self.assertEqual((group['tasks'], group['reviewed_attempts'], group['tasks_first_review_passed']), (1, 2, 1))
        self.assertEqual(group['behavior']['consecutive_reads_same_path'], 1)
        self.db.execute("INSERT INTO chat_messages(task_id,sender_type,body) VALUES(?,?,?)", ('one', 'user', json.dumps({
            'timestamp': (BASE + timedelta(seconds=40)).isoformat(), 'content': PRIVATE})))
        amended = audit.report(self.file, task_ids=['one'])['cases'][0]
        self.assertEqual(amended['post_approval'], {'new_request': True})
        self.assertEqual(amended['from_creation_s'], {'first_qa_pass': 2})
        self.assertNotIn(PRIVATE, json.dumps(amended))

    def test_delivery_event_without_new_model_usage_extends_the_first_qa_interval(self):
        self.record(0, 'agent_changed', status='running')
        self.record(1, 'role_activity', usage=(13, 2, None))
        self.record(2, 'quality_review', agent='qa', subject='a', passed=True)
        self.record(3, 'agent_changed', status='failed')
        self.record(30, 'agent_changed', status='succeeded')
        case = audit.report(self.file, task_ids=['one'])['cases'][0]
        self.assertEqual(case['post_approval'], {
            'wall_s': 28, 'additional_reviews': 0, 'tools': 0, 'new_request': False, 'settled_usage': None})
        self.assertEqual(case['root_attempts'], 1)

    def test_reflection_metering_is_separate_and_reservations_are_not_usage(self):
        self.record(1, 'role_activity', usage=(40, 5, 18))
        self.db.executemany('INSERT INTO memory_jobs VALUES (?,?)', [('r', 'one'), ('x', 'two')])
        self.db.executemany('INSERT INTO memory_reflection_requests VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)', [
            (1, 'r', 9000, MODEL, 'low', 61, 7, 31, 500, 3, 0, 2, 'completed'),
            (2, 'r', 8000, MODEL, 'low', None, None, None, 4000, None, 1, 0, 'timeout'),
            (3, 'r', 7000, MODEL, 'low', 70, 2, None, 400, 7, 1, 0, 'incomplete'),
            (4, 'r', 6000, None, None, None, None, None, None, None, 0, 0, None),
            (5, 'x', 5000, PRIVATE, 'high', 96, 7, 41, 300, 1, 0, 0, 'completed'),
        ])
        result = audit.report(self.file, task_ids=['one'])
        self.assertNotIn(PRIVATE, json.dumps(result))
        self.assertEqual(result['groups'][0]['usage']['input_including_cached'], 40)
        case, = result['cases']
        self.assertEqual(case['usage']['input_including_cached'], 40)
        self.assertEqual(case['reflection']['usage']['input_including_cached'], 131)
        self.assertEqual(case['reflection']['missing_receipts'], 2)
        known, unknown = result['reflections']
        self.assertEqual(known['usage']['uncached_input_known'], 30)
        self.assertEqual(known['usage']['input_cache_breakdown_missing'], 70)
        self.assertEqual(known['outcomes'], {'completed': 1, 'incomplete': 1, 'timeout': 1})
        self.assertEqual((known['median_duration_ms'], known['median_first_progress_ms']), (500, 5))
        self.assertEqual((known['session_reused'], known['tool_rounds']), (2, 2))
        self.assertIsNone(unknown['usage'])
        self.assertIsNone(unknown['model'])

    def test_plain_program_exit_is_distinct_from_a_host_deadline(self):
        self.record(1, 'role_activity', usage=(11, 2, 0))
        self.record(2, 'tool_call', tool='run', exit_code=-2)
        self.record(3, 'agent_changed', status='failed')
        root, = self.report()
        self.assertEqual(root['failed_tools'], {'run': 1})
        self.assertNotIn('host_timeouts', root['behavior'])

    def test_decisions_check_exact_utf8_ranges_without_exporting_text(self):
        self.record(1, 'role_activity', usage=(10, 1, 1))
        self.record(2, 'agent_changed', status='succeeded')
        entries = [
            {'step': {'step': 'inspect', 'pattern': PRIVATE},
             'observation': f'@10 {PRIVATE}:1:secret\n@14 :2:another\n@17 other:3:text\n'},
            {'step': {'step': 'read', 'file': PRIVATE, 'offset': 10}, 'observation': '中文',
             'read_total': 32},
            {'step': {'step': 'read', 'file': PRIVATE, 'offset': 16}, 'observation': 'xx',
             'read_total': 32},
            {'step': {'step': 'inspect', 'pattern': 'keyword'},
             'observation': f'@25 {PRIVATE}:12:secret\n@31 :15:{PRIVATE}\n'},
            {'step': {'step': 'read', 'file': PRIVATE, 'offset': 30}, 'observation': 'ok',
             'read_total': 32},
            {'step': {'step': 'read', 'file': PRIVATE, 'offset': 9},
             'observation': '(read failed: Invalid UTF-8 byte offset 9.)'},
            {'step': {'step': 'delegate', 'shared_context': PRIVATE, 'tasks': [
                {'economy': True, 'instruction': PRIVATE}, {'instruction': PRIVATE}]},
             'observation': PRIVATE},
        ]
        for seq, items in enumerate([entries[:2], entries[2:]]):
            self.db.execute("INSERT INTO context_batches VALUES('one','a','executor',?,?)",
                            (seq, json.dumps([items, []])))
        self.assertNotIn('decisions', audit.report(self.file, task_ids=['one'])['cases'][0])
        report = audit.report(self.file, task_ids=['one'], decisions=True)
        self.assertNotIn(PRIVATE, json.dumps(report))
        entry, = report['cases'][0]['decisions']
        self.assertEqual(entry['model'], MODEL)
        self.assertEqual(entry['counts'], {
            'inspections': 2, 'inspections_with_byte_hits': 2, 'reads': 4, 'read_bytes': 10,
            'reads_of_located_files': 3, 'starts_at_hit': 1, 'covers_hit': 2,
            'same_file_after_partial': 1, 'starts_at_next_offset': 1, 'split_utf8': 1,
            'delegations': 1, 'assignments': 2, 'economy_requests': 1, 'shared_context_requests': 1,
        })
        with self.assertRaisesRegex(ValueError, 'requires'):
            audit.report(self.file, workspace=self.root, decisions=True)

    def test_grouped_inspections_keep_all_hits_and_count_probes_separately(self):
        entries = [
            {'step': {'step': 'inspect','pattern': PRIVATE}, 'observation': f'@0 {PRIVATE}:1:x',
             'read_plan': {'index': 0, 'requested': 2}},
            {'step': {'step': 'inspect','pattern': PRIVATE}, 'observation': '@9 other:2:y',
             'read_plan': {'index': 1, 'requested': 2}},
            {'step': {'step': 'read','file': PRIVATE}, 'observation': 'xy', 'read_total': 2},
            {'step': {'step': 'conversation', 'action': 'autonomous_probe_workspace','workspace': PRIVATE},
             'observation': PRIVATE, 'read_plan': {'index': 0, 'requested': 3}},
            {'step': {'step': 'conversation', 'action': 'get_todo'}, 'observation': PRIVATE},
        ]
        self.db.execute("INSERT INTO context_batches VALUES('one','a','executor',?,?)",
                        (1, json.dumps([entries, []])))
        report = audit.report(self.file, task_ids=['one'], decisions=True)
        self.assertNotIn(PRIVATE, json.dumps(report))
        counts = report['cases'][0]['decisions'][0]['counts']
        self.assertEqual(counts['covers_hit'], 1)
        self.assertEqual(counts['inspections_with_byte_hits'], 2)
        self.assertEqual(counts['grouped_inspect_plans'], 1)
        self.assertEqual(counts['grouped_inspect_ranges_executed'], 2)
        self.assertEqual(counts['probes'], 1)
        self.assertEqual(counts['probe_ranges_requested'], 3)
        self.assertEqual(counts['grouped_probe_ranges_executed'], 1)

    def test_probe_windows_use_real_utf8_bytes_and_separate_workspaces_and_actors(self):
        def read(workspace, start, text, cursor=None):
            return {'step': {'step': 'conversation', 'action': 'autonomous_probe_workspace',
                             'mode': 'read', 'offset': start},
                    'observation': json.dumps({'mode':'read', 'workspace': workspace, 'path': PRIVATE,
                                              'offset': start, 'text': text, 'next_offset': cursor})}

        entries = [read(PRIVATE, 0, '甲abc', 6), read(PRIVATE, 3, 'def', 6),
                   read(PRIVATE, 6, 'z'), read(PRIVATE, 0, '乙', 3),
                   read('other', 0, '乙'), read(PRIVATE, 2, ''),
                   {'step': {'step':'conversation', 'action':'autonomous_probe_workspace', 'mode':'read'},
                    'observation': json.dumps({'error': PRIVATE})},
                   {'step': {'step':'conversation', 'action':'autonomous_probe_workspace', 'mode':'search'},
                    'observation': json.dumps({'mode':'search', 'matches':[PRIVATE], 'next_offset':1})}]
        for actor, group in [('a', entries), ('b', entries[:1])]:
            self.db.execute("INSERT INTO context_batches VALUES('one',?,'executor',?,?)",
                            (actor, 1, json.dumps([group, []])))
        report = audit.report(self.file, task_ids=['one'], decisions=True)
        self.assertNotIn(PRIVATE, json.dumps(report))
        first, second = [d['counts'] for d in report['cases'][0]['decisions']]
        self.assertEqual(first['probes'], 8)
        self.assertEqual(first['probe_errors'], 1)
        self.assertEqual(first['probe_reads'], 6)
        self.assertEqual(first['probe_partial_reads'], 3)
        self.assertEqual(first['probe_read_bytes'], 16)
        self.assertEqual(first['probe_overlapping_bytes'], 6)
        self.assertEqual(second['probe_overlapping_bytes'], 0)

    def test_decisions_distinguish_grouped_reads_and_cancelled_suffixes(self):
        def read(offset, index, requested):
            return {'step': {'step': 'read', 'file': PRIVATE, 'offset': offset},
                    'observation': 'xy', 'read_total': 40,
                    'read_plan': {'index': index, 'requested': requested}}

        entries = [read(0, 0, 2), read(2, 1, 2), read(4, 0, 1), read(6, 0, 3)]
        entries[-1].update(read_total=None, observation='(read failed: missing)')
        for seq, entry in enumerate(entries):
            self.db.execute("INSERT INTO context_batches VALUES('one','a','executor',?,?)",
                            (seq, json.dumps([[entry], []])))
        case = audit.report(self.file, task_ids=['one'], decisions=True)['cases'][0]
        self.assertNotIn(PRIVATE, json.dumps(case))
        counts = case['decisions'][0]['counts']
        self.assertEqual(counts['reads'], 4)
        self.assertEqual(counts['recorded_read_ranges'], 4)
        self.assertEqual(counts['read_plans'], 3)
        self.assertEqual(counts['grouped_read_plans'], 2)
        self.assertEqual(counts['grouped_read_ranges_executed'], 3)
        self.assertEqual(counts['read_ranges_requested'], 6)
        self.assertEqual(counts['same_file_after_partial'], 1)
        self.assertEqual(counts['starts_at_next_offset'], 1)

    def test_only_unambiguous_tool_to_recall_intervals_are_measured(self):
        self.record(1, 'role_activity', usage=(10, 1, 1))
        self.record(10, 'agent_changed', status='succeeded')
        entry = {'step': {'step': 'inspect', 'pattern': PRIVATE}, 'observation': PRIVATE}
        self.db.execute("INSERT INTO context_batches VALUES('one','a','executor',0,?)",
                        (json.dumps([[dict(entry, activity_id=str(i)) for i in [2, 3, 7]], []]),))
        self.db.execute("INSERT INTO agent_nodes VALUES('one','a','assistant')")
        self.db.execute("INSERT INTO agent_nodes VALUES('two','b','assistant')")

        def at(seconds):
            return (BASE + timedelta(seconds=seconds)).isoformat()

        def receipt(seconds, task='one'):
            body = {'task_id': task, 'packet': {'role': 'assistant', 'items': [PRIVATE]},
                    'created_at': at(seconds)}
            self.db.execute("INSERT INTO memory_usages(body) VALUES(?)", (json.dumps(body),))

        def sample():
            report = audit.report(self.file, task_ids=['one', 'two'], decisions=True)
            self.assertNotIn(PRIVATE, json.dumps(report))
            return report['cases'][0]['decisions'][0].get('tool_to_recall_ms')

        for second in [2, 3, 7]:
            self.db.execute("""INSERT INTO chat_messages(task_id, id, sender_type, body, sender_role, kind, private)
                VALUES('one',?,'role',?,'a','tool',0)""", (str(second), json.dumps({'timestamp': at(second)})))
        receipt(1)
        receipt(2.005)
        receipt(3.2, task='two')
        receipt(5.5)
        self.assertIsNone(sample())  # incomplete last callback
        receipt(7.012)
        self.assertEqual(sample(), {'samples': 3, 'median': 12, 'p95': 2500,
                                    'max': 2500, 'total': 2517, 'over_1s': 1})
        self.db.execute("INSERT INTO agent_nodes VALUES('one','also','assistant')")
        self.assertIsNone(sample())  # memory receipts carry role but no agent ID
        self.db.execute("DELETE FROM agent_nodes WHERE id='also'")
        self.db.execute("UPDATE chat_messages SET private=1 WHERE seq=3")
        self.assertIsNone(sample())
        self.db.execute("UPDATE chat_messages SET private=0")
        self.db.execute("UPDATE memory_usages SET body=json_set(body,'$.created_at',?) WHERE seq=2",
                        (at(3.5),))
        self.assertIsNone(sample())  # counts match, chronology does not

    def test_grouped_reads_pair_the_final_receipt_with_the_next_recall(self):
        self.record(1, 'role_activity', usage=(10, 1, 1))
        self.record(12, 'agent_changed', status='succeeded')
        self.db.execute("INSERT INTO agent_nodes VALUES('one','a','assistant')")

        def at(seconds):
            return (BASE + timedelta(seconds=seconds)).isoformat()

        def timing():
            report = audit.report(self.file, task_ids=['one'], decisions=True)
            self.assertNotIn(PRIVATE, json.dumps(report))
            entries = report['cases'][0]['decisions']
            return entries[0].get('tool_to_recall_ms')

        for when in [1, 3.009, 5, 6.015]:
            body = {'task_id': 'one', 'packet': {'role': 'assistant'}, 'created_at': at(when)}
            self.db.execute("INSERT INTO memory_usages(body) VALUES(?)", (json.dumps(body),))
        steps = []
        for seq, when in enumerate([2, 3, 6]):
            ref = f'{PRIVATE}{seq}'
            self.db.execute("""INSERT INTO chat_messages(task_id, id, sender_type, body, sender_role, kind, private)
                VALUES('one',?,'role',?,'a','tool',0)""", (ref, json.dumps({'timestamp': at(when)})))
            if seq == 2:
                steps.append({'step': {'step': 'recall'}})
            steps.append({'activity_id': ref, 'step': {'step': 'read', 'file': PRIVATE},
                          'read_plan': {'index': seq if seq < 2 else 0, 'requested': 3 if seq < 2 else 1},
                          'observation': PRIVATE})
        # The final range of a plan may be cancelled. A recall action
        # advances the model without adding a public tool message.
        for seq, group in enumerate([steps[:1], steps[1:]]):
            self.db.execute("INSERT INTO context_batches VALUES('one','a','executor',?,?)",
                            (seq, json.dumps([group, []])))
        self.assertEqual(timing(), {'samples': 2, 'median': 12, 'p95': 15,
                                    'max': 15, 'total': 24, 'over_1s': 0})
        # A single call can also have several inspections or patrol probes.
        for kind in ['inspect', 'conversation']:
            for i in [0, 1]:
                steps[i]['step'] = {'step': kind, 'action': 'autonomous_probe_workspace'}
                group = steps[:1] if i == 0 else steps[1:]
                self.db.execute("UPDATE context_batches SET body=? WHERE seq=?",
                                (json.dumps([group, []]), i))
                if i == 0:
                    self.assertIsNone(timing())  # two different actions cannot share a call
                else:
                    self.assertEqual(timing()['total'], 24)
        self.db.execute("UPDATE chat_messages SET id='other' WHERE seq=2")
        self.assertIsNone(timing())  # chronological counts alone would match
        self.db.execute("UPDATE chat_messages SET id=? WHERE seq=2", (PRIVATE + '1',))
        for key, bad in [('index', 2), ('requested', 2)]:
            self.db.execute("UPDATE context_batches SET body=json_set(body,?,?) WHERE seq=1",
                            (f'$[0][0].read_plan.{key}', bad))
            self.assertIsNone(timing())
            self.db.execute("UPDATE context_batches SET body=? WHERE seq=1", (json.dumps([steps[1:], []]),))
        self.db.execute("UPDATE chat_messages SET body=json_set(body,'$.timestamp',?) WHERE seq=1",
                        (at(0.95),))
        self.assertIsNone(timing())  # initial range predates the plan

    def test_decisions_keep_unknown_roles_and_switches_unattributed(self):
        for agent in ['a', 'b']:
            entry = {'step': {'step': 'inspect', 'pattern': 'x'},
                     'observation': f'path: {PRIVATE}'}
            self.db.execute("INSERT INTO context_batches VALUES('one',?,'executor',0,?)",
                            (agent, json.dumps([[entry], []])))
        for at, model in [(1, MODEL), (3, 'other')]:
            self.record(at, 'role_activity', model=model, usage=(20, 1, 2))
            self.record(at + 1, 'agent_changed', status='succeeded')
        summary = audit.report(self.file, task_ids=['one'], decisions=True)['cases'][0]
        mixed, unknown = summary['decisions']
        self.assertEqual(mixed['selection_source'], 'mixed_bindings')
        self.assertEqual(unknown['selection_source'], 'unresolved')
        self.assertTrue(all(row['model'] is None for row in summary['decisions']))

    def test_guidance_windows_use_recorded_revisions_and_ignore_unmarked_history(self):
        profile = {'model': MODEL, 'reasoning_effort': 'custom-medium', 'transport': 'agent',
                   'profile_id': PRIVATE, 'preset': 'gemini', 'guidance': 'model',
                   'revision': '0123456789abcdef', 'unexpected': PRIVATE}
        changed = dict(profile, revision='fedcba9876543210')
        for task in ['one', 'two']:
            self.record(1, 'role_activity', task=task, usage=(10, 1, 1))
            self.record(2, 'agent_changed', task=task, status='succeeded')
            unmarked = {'step': {'step': 'read', 'file': PRIVATE}, 'read_total': 100,
                        'observation': 'OK'}
            rows = [unmarked, {'step': {'step': 'replace', 'file': PRIVATE}, 'decision_profile': profile,
                               'observation': f'Edit conflict: {PRIVATE}'}, unmarked]
            if task == 'one':
                rows.extend([dict(unmarked, decision_profile=changed), unmarked])
            self.db.execute("INSERT INTO context_batches VALUES(?,'a','executor',0,?)",
                            (task, json.dumps([rows, []])))
        result = audit.report(self.file, task_ids=['one', 'two'], decisions=True)
        self.assertNotIn(PRIVATE, json.dumps(result))
        old, new = result['guidance_groups']
        self.assertEqual((old['revision'], old['connection'], old['case_numbers'], old['steps']),
                         (profile['revision'], 'connector#1', [1, 2], 4))
        self.assertEqual(old['counts']['reads'], 2)
        self.assertEqual(old['counts']['replace_conflicts'], 2)
        self.assertEqual(old['counts']['rereads_after_conflict'], 2)
        self.assertEqual((new['revision'], new['case_numbers'], new['steps']),
                         (changed['revision'], [1], 2))
        self.assertEqual(new['counts']['reads'], 2)
        self.assertEqual(new['counts']['same_file_after_partial'], 1)
        self.assertEqual(result['cases'][0]['decisions'][0]['counts']['reads'], 4)

    def test_guidance_groups_do_not_mix_efforts_transports_or_connections(self):
        self.record(1, 'role_activity', usage=(10, 1, 1))
        self.record(2, 'agent_changed', status='succeeded')
        config = dict(model=MODEL, reasoning_effort='high', profile_id=PRIVATE,
                      transport='functions', preset='generic', guidance='shared')
        rows = [{'step': {'step': 'run'}, 'decision_profile': entry, 'observation': PRIVATE}
                for entry in [config, dict(config, profile_id=PRIVATE + '2'),
                              dict(config, reasoning_effort='low'), dict(config, transport='agent')]]
        self.db.execute("INSERT INTO context_batches VALUES('one','a','executor',0,?)",
                        (json.dumps([rows, []]),))
        report = audit.report(self.file, task_ids=['one'], decisions=True)
        self.assertNotIn(PRIVATE, json.dumps(report))
        self.assertEqual(len(report['guidance_groups']), 4)
        for row in report['guidance_groups']:
            self.assertIsNone(row['revision'])
            self.assertEqual(row['steps'], 1)
            self.assertEqual(row['counts']['commands'], 1)
        self.assertNotIn('guidance_groups', audit.report(self.file, task_ids=['one']))

    def test_cache_is_clamped_per_settlement_not_after_summing(self):
        sample = normalize_usage([(10, 1, 20), (30, 5, 0), (9, 8, None)])
        self.assertEqual(sample['cached_input_known'], 10)
        self.assertEqual(sample['uncached_input_known'], 30)
        self.assertEqual(sample['input_cache_breakdown_missing'], 9)
        self.assertIsNone(normalize_usage([(0, 0, None)]))


if __name__ == '__main__':
    unittest.main()
