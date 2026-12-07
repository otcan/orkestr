"""Root-only OpenBao reader for native desktop input."""
from http.client import HTTPException
import json
import re
import urllib.error
import urllib.request

CONFIG = '/etc/orkestr/desk-login/openbao.json'
SLUG = re.compile(r'[a-z0-9][a-z0-9-]{0,62}')
UUID = re.compile(r'[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}')
FIELDS = ('password', 'username')
RESPONSE_LIMIT = 1024**2
INDEX_LIMIT = 4 * RESPONSE_LIMIT


def validate_arguments(slug, field):
    if field not in FIELDS or not SLUG.fullmatch(slug):
        raise ValueError('controller_credential_arguments')


def proven_operation(environment, conversation):
    proven = environment.get('ORKESTR_HOST_EXEC_SOURCE_CONVERSATION', '')
    operation = environment.get('ORKESTR_HOST_EXEC_OPERATION_ID', '')
    if not UUID.fullmatch(proven) or not re.fullmatch(r'[A-Za-z0-9._:-]{1,128}', operation):
        raise ValueError('controller_proven_host_exec_required')
    if proven != conversation:
        raise ValueError('controller_conversation_mismatch')
    return operation


def read_field(http_opener, protected, listener_identity, slug, field, conversation, operation):
    # Use the same AppRole and exact KV v2 path as orkestr-cred. Read directly
    # in the controller so neither the login nor the value passes to a child.
    validate_arguments(slug, field)
    config = read_config(protected)
    require_index_grant(protected, config['index'], slug, conversation)
    url = config['url']
    port = int(url.rsplit(':', 1)[1])

    def listener():
        try:
            return listener_identity('openbao.service', port)
        except Exception:
            raise ValueError('controller_openbao_listener_unavailable') from None

    identity = listener()

    def check_listener():
        if listener() != identity:
            raise ValueError('controller_openbao_listener_changed')

    http = http_opener(check_listener)
    headers = {'Accept': 'application/json', 'X-Orkestr-Chat': conversation,
               'X-Orkestr-Operation': operation, 'X-Orkestr-Tool': 'desktop-control'}
    login = call(http, url, 'auth/approle/login', headers,
                 {'role_id': config['role_id'], 'secret_id': config['secret_id']})
    auth = login.get('auth')
    token = auth.get('client_token') if isinstance(auth, dict) else None
    if not isinstance(token, str) or not re.fullmatch(r'[A-Za-z0-9._-]{1,512}', token):
        raise ValueError('controller_openbao_reader_rejected')
    headers['X-Vault-Token'] = token
    try:
        path = f"{config['mount']}/data/{config['prefix']}/{slug}"
        record = call(http, url, path, headers, credential=True).get('data')
    finally:
        try:
            call(http, url, 'auth/token/revoke-self', headers, {}, revoke=True)
        except ValueError:
            pass  # The reader token also has a short server-side TTL.

    metadata = record.get('metadata') if isinstance(record, dict) else None
    custom = metadata.get('custom_metadata') if isinstance(metadata, dict) else None
    if (not isinstance(custom, dict) or custom.get('type') not in ('password', 'token', 'api_key')
            or metadata.get('deletion_time') or metadata.get('destroyed')):
        raise ValueError('controller_openbao_record_invalid')
    allowed = custom.get('allowed')
    if not isinstance(allowed, str) or conversation not in (item.strip() for item in allowed.split(',')):
        raise ValueError('controller_credential_unavailable_to_chat')
    fields = record.get('data')
    value = fields.get(field) if isinstance(fields, dict) else None
    if not isinstance(value, str) or not value:
        raise ValueError('controller_credential_field_missing')
    return value


def read_config(protected):
    try:
        config = private_json(protected, CONFIG, 65536)
    except (OSError, ValueError):
        raise ValueError('controller_openbao_configuration_unavailable') from None
    if (not isinstance(config, dict) or config.get('format') != 'orkestr-desk-login-openbao-v1'
            or not re.fullmatch(r'http://127\.0\.0\.1:[0-9]{2,5}', str(config.get('url')))
            or not 1 <= int(config['url'].rsplit(':', 1)[1]) <= 65535
            or not re.fullmatch(r'/[A-Za-z0-9._/-]{1,200}\.json', str(config.get('index')))
            or any(not UUID.fullmatch(str(config.get(key))) for key in ('role_id', 'secret_id'))
            or any(not SLUG.fullmatch(str(config.get(key))) for key in ('mount', 'prefix'))):
        raise ValueError('controller_openbao_configuration_invalid')
    return config


def private_json(protected, path, limit):
    path = protected(path)
    if path.stat().st_mode & 0o077:
        raise ValueError
    with path.open('rb') as stream:
        raw = stream.read(limit + 1)
    if len(raw) > limit:
        raise ValueError
    return json.loads(raw)


def require_index_grant(protected, path, slug, conversation):
    try:
        index = private_json(protected, path, INDEX_LIMIT)
    except (OSError, ValueError):
        raise ValueError('controller_openbao_index_unavailable') from None
    if (not isinstance(index, dict) or index.get('format') != 'orkestr-openbao-index-v1'
            or not isinstance(index.get('items'), list)):
        raise ValueError('controller_openbao_index_unavailable')
    for row in index['items']:
        if isinstance(row, dict) and row.get('slug') == slug:
            allowed = row.get('allowed')
            if isinstance(allowed, list) and conversation in allowed:
                return
            break
    raise ValueError('controller_credential_unavailable_to_chat')


def call(http, url, path, headers, body=None, *, credential=False, revoke=False):
    request = urllib.request.Request(f'{url}/v1/{path}',
        data=json.dumps(body).encode() if body is not None else None,
        headers={**headers, 'Content-Type': 'application/json'} if body is not None else headers)
    try:
        with http.open(request, timeout=5) as response:
            if revoke:
                return None
            raw = response.read(RESPONSE_LIMIT + 1)
    except urllib.error.HTTPError as error:
        error.close()
        if credential and error.code == 404:
            raise ValueError('controller_credential_unavailable_to_chat') from None
        if error.code == 429:
            raise ValueError('controller_openbao_rate_limited') from None
        if error.code in (400, 401, 403):
            raise ValueError('controller_openbao_reader_rejected') from None
        raise ValueError('controller_openbao_unavailable') from None
    except (OSError, HTTPException):
        raise ValueError('controller_openbao_unavailable') from None
    try:
        answer = json.loads(raw) if len(raw) <= RESPONSE_LIMIT else None
    except ValueError:
        raise ValueError('controller_openbao_response_invalid') from None
    if not isinstance(answer, dict):
        raise ValueError('controller_openbao_response_invalid')
    return answer
