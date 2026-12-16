"""Compare private canonical snapshots; schema removal never excuses data loss."""
from autonomy_audit import read_snapshot, write_private
from autonomy_schema import TABLES, ADDED_COLUMNS, CHANGED_SCHEMA, catalog, MIN_VERSION, MAX_VERSION
from snapshot import need, sha


def _versions(snapshot):
    files, introduced = catalog()
    versions = [row['version'] for row in snapshot['migrations']]
    need(bool(versions) and MIN_VERSION <= versions[-1] <= MAX_VERSION,
         'autonomy_schema_unsupported')
    need(versions == [v for v in files if v <= versions[-1]], 'autonomy_migration_history_incomplete')
    need(all(row['checksum'] == files[row['version']] for row in snapshot['migrations']),
         'autonomy_migration_checksum')
    need(set(snapshot['tables']) == {name for name in TABLES if introduced[name] <= versions[-1]},
         'autonomy_canonical_table_missing')
    for table in snapshot['tables'].values():
        need(all(set(row['values']) == set(table['columns'])
                 and row['identity'] == [row['values'][key] for key in table['keys']]
                 for row in table['rows']), 'autonomy_snapshot_identity')
    return set(versions)


def compare(before, after, mode='shadow', rollback_target=None):
    need(mode in {'shadow', 'rollback'}, 'autonomy_compare_mode')
    old_versions, new_versions = _versions(before), _versions(after)
    old_latest, new_latest = max(old_versions), max(new_versions)
    if mode == 'rollback':
        need(rollback_target == new_latest and MIN_VERSION <= new_latest <= old_latest,
             'autonomy_rollback_target')
        need(new_versions <= old_versions, 'autonomy_rollback_migration_order')
    else:
        need(rollback_target is None and old_versions <= new_versions,
             'autonomy_shadow_migration_order')
    _, introduced = catalog()
    crossed = old_versions ^ new_versions
    differences, schema_only = [], []
    if before['continuous_usage'] != after['continuous_usage']:
        differences.append({'code': 'continuous_usage_changed', 'table': 'ledger_continuous_goals'})
    for name in sorted(set(before['tables']) | set(after['tables'])):
        old, new = before['tables'].get(name), after['tables'].get(name)
        if old is None or new is None:
            present = old if old is not None else new
            change = 'table_removed' if new is None else 'table_added'
            item = {'code': change, 'table': name, 'rows': len(present['rows'])}
            if introduced.get(name) in crossed and not present['rows']:
                schema_only.append(item)
            else:
                differences.append(item)
            continue
        if old['keys'] != new['keys']:
            differences.append({'code': 'identity_columns_changed', 'table': name})
            continue
        if old['schema_digest'] != new['schema_digest']:
            for key in sorted(set(old['schema_objects']) | set(new['schema_objects'])):
                old_digest, new_digest = old['schema_objects'].get(key), new['schema_objects'].get(key)
                if old_digest == new_digest:
                    continue
                item = {'code': 'schema_object_changed', 'table': name, 'object': key,
                        'before_digest': old_digest, 'after_digest': new_digest}
                (schema_only if CHANGED_SCHEMA.get(key) in crossed else differences).append(item)
        removed, added = set(old['columns']) - set(new['columns']), set(new['columns']) - set(old['columns'])
        for column in sorted(removed | added):
            present = old if column in removed else new
            item = {'code': 'column_removed' if column in removed else 'column_added',
                    'table': name, 'column': column}
            neutral = all(record['values'][column] is None for record in present['rows'])
            if ADDED_COLUMNS.get((name, column)) in crossed and neutral:
                schema_only.append(item)
            else:
                differences.append(item)
        old_rows = {sha(row['identity']): row for row in old['rows']}
        new_rows = {sha(row['identity']): row for row in new['rows']}
        need(len(old_rows) == len(old['rows']) and len(new_rows) == len(new['rows']),
             'autonomy_duplicate_canonical_identity')
        for key in sorted(set(old_rows) | set(new_rows)):
            old_row, new_row = old_rows.get(key), new_rows.get(key)
            row = old_row if old_row is not None else new_row
            identity = {'table': name, 'identity': row['identity']}
            if old_row is None or new_row is None:
                differences.append({**identity, 'code': 'row_removed' if new_row is None else 'row_added'})
                continue
            changed = [column for column in sorted(set(old['columns']) & set(new['columns']))
                       if old_row['values'][column] != new_row['values'][column]]
            if changed:
                differences.append({**identity, 'code': 'row_changed', 'columns': changed})
    return {'format': 'orkestr-thread-autonomy-comparison', 'version': 1, 'mode': mode,
            'before_snapshot': before['snapshot_id'], 'after_snapshot': after['snapshot_id'],
            'before_schema': old_latest, 'after_schema': new_latest,
            'preserved': not differences, 'differences': differences,
            'schema_only': schema_only, 'unresolved_before': before['unresolved'],
            'unresolved_after': after['unresolved'], 'dispatch_allowed': False,
            'rollback_authorized': False, 'live_cutover_proven': False}


def compare_to_file(before_path, after_path, output, mode='shadow', rollback_target=None):
    value = compare(read_snapshot(before_path), read_snapshot(after_path), mode, rollback_target)
    write_private(output, {**value, 'digest': sha(value)})
    return {key: value[key] for key in ('mode', 'before_schema', 'after_schema', 'preserved',
                                      'dispatch_allowed', 'rollback_authorized', 'live_cutover_proven')} | {
        'differences': len(value['differences']), 'schema_only': len(value['schema_only']),
        'unresolved_before': len(value['unresolved_before']), 'unresolved_after': len(value['unresolved_after'])}
