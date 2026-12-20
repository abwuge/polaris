"""Reductions shared by the batch and model audits. No model calls or DB writes."""
from collections import Counter
from datetime import datetime


ROLES = {'assistant', 'tech_director', 'executor', 'quality_gate', 'reflection'}
TOOL_NAMES = {'inspect', 'read', 'edit', 'replace', 'run', 'delegate', 'recall', 'conversation',
              'list_models', 'generate_image', 'deliver', 'finish', 'other'}


def enum(val, allowed):
    return val if val in allowed else 'other'


def stamp(x):
    return datetime.fromisoformat(x.replace('Z', '+00:00')).timestamp()


def connection_alias(profiles, profile_id):
    """Keep deleted connections distinct without exporting their stored IDs."""
    if not profile_id:
        return None
    if profile_id not in profiles:
        profiles[profile_id] = f'retired#{len(profiles) + 1}'
    return profiles[profile_id]


def normalize_usage(tuples):
    """Match RecordedUsage. No settlement is different from measured zero."""
    counts = Counter()
    for inputs, outputs, cached in tuples:
        if not (inputs or outputs):
            continue
        counts['metered_events'] += 1
        counts['input_including_cached'] += inputs
        counts['output'] += outputs
        if cached is None:
            counts['input_cache_breakdown_missing'] += inputs
        else:
            counts['cached_input_known'] += min(max(cached, 0), inputs)
        counts['reported_rows_with_cache'] += cached is not None
    if not counts:
        return None
    if counts['reported_rows_with_cache']:
        counts['uncached_input_known'] = (counts['input_including_cached']
                                          - counts['input_cache_breakdown_missing']
                                          - counts['cached_input_known'])
    return dict(counts)
