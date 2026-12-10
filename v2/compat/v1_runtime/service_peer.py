"""Root-published Core identity bound to the actual connected HTTP socket.

A matching port or health string grants no peer identity. The accepted reverse
TCP tuple must be held by the exact original Core process before every send.
This privileged Linux operator transport never discovers authority from labels.
"""
import errno
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import re
import select
import socket
import stat
import struct
import threading
import time
import uuid

FORMAT='orkestr-core-http-peer-v1'
MAX_DESCRIPTOR=16384
MAX_EXECUTABLE=512*1024*1024
_HASHES={}
_HASH_LOCK=threading.Lock()

# Linux UAPI: netlink.h, sock_diag.h and inet_diag.h.
_NETLINK_SOCK_DIAG = 4
_SOCK_DIAG_BY_FAMILY = 20
_NLMSG_ERROR, _NLMSG_DONE = 2, 3
_NLM_F_REQUEST, _NLM_F_MULTI, _NLM_F_DUMP = 1, 2, 0x300
_TCP_ESTABLISHED = 1
_NL_HEADER = struct.Struct('=IHHII')
_DIAG_REQUEST = struct.Struct('=BBBBI')
_DIAG_MSG = struct.Struct('=BB2x36sI20xII')
_INT = struct.Struct('=i')
_KERNEL = (0, 0)
_DIAG_UNAVAILABLE = (errno.EAFNOSUPPORT, errno.EPROTONOSUPPORT, errno.EOPNOTSUPP)


class PeerError(RuntimeError):pass


def require(value,reason):
    if not value:raise PeerError(reason)


def _proof_time_left(deadline):
    remaining = deadline - time.monotonic()
    require(remaining > 0, 'peer_proof_deadline_expired')
    return remaining


def _sock_diag_open():
    if not hasattr(socket, 'AF_NETLINK'):
        return None
    try:
        return socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, _NETLINK_SOCK_DIAG)
    except OSError as error:
        if error.errno in _DIAG_UNAVAILABLE:
            return None
        raise


def _diag_exchange(diag, port_id, seq, deadline, request, flags=0):
    message = _NL_HEADER.pack(_NL_HEADER.size + len(request), _SOCK_DIAG_BY_FAMILY,
                              _NLM_F_REQUEST | flags, seq, port_id) + request
    diag.settimeout(_proof_time_left(deadline))
    require(diag.sendto(message, _KERNEL) == len(message), 'peer_kernel_proof_unavailable')
    diag.settimeout(_proof_time_left(deadline))
    data, _, recv_flags, sender = diag.recvmsg(8192)
    _proof_time_left(deadline)
    require(sender == _KERNEL and not recv_flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC)
            and len(data) >= _NL_HEADER.size, 'peer_kernel_proof_unavailable')
    length, kind, flags, got_seq, pid = _NL_HEADER.unpack_from(data)
    require((length, got_seq, pid) == (len(data), seq, port_id), 'peer_kernel_proof_unavailable')
    payload = data[_NL_HEADER.size:]
    if kind == _NLMSG_ERROR:
        # With NETLINK_CAP_ACK and NETLINK_EXT_ACK disabled (the default), a
        # negative error echoes the whole request. An ACK alone proves nothing.
        require(flags == 0 and payload[_INT.size:] == message, 'peer_kernel_proof_unavailable')
        error, = _INT.unpack_from(payload)
        require(error < 0, 'peer_kernel_proof_unavailable')
        return kind, error
    if kind == _NLMSG_DONE:
        require(flags == _NLM_F_MULTI and len(payload) == _INT.size, 'peer_kernel_proof_unavailable')
        return kind, _INT.unpack(payload)[0]
    require(kind == _SOCK_DIAG_BY_FAMILY and flags == 0, 'peer_kernel_proof_unavailable')
    return kind, payload


def _diag_request(states, sock_id):
    return _DIAG_REQUEST.pack(socket.AF_INET, socket.IPPROTO_TCP, 0, 0, states) + sock_id


def _diag_tcp_row(diag, port_id, seq, deadline, local, remote):
    endpoints = (struct.pack('!HH', local[1], remote[1])
                 + socket.inet_aton(local[0]) + bytes(12)
                 + socket.inet_aton(remote[0]) + bytes(12))
    # Look up the exact unbound IPv4 tuple. INET_DIAG_NOCOOKIE lets us read
    # both inodes, which are checked against the actual FD and the Core table.
    request = _diag_request(1 << _TCP_ESTABLISHED, endpoints + struct.pack('=III', 0, 0xffffffff, 0xffffffff))
    kind, reply = _diag_exchange(diag, port_id, seq, deadline, request)
    if kind == _NLMSG_ERROR and reply == -errno.ENOENT:
        return None
    require(kind == _SOCK_DIAG_BY_FAMILY and len(reply) >= _DIAG_MSG.size, 'peer_kernel_proof_unavailable')
    family, state, actual, interface, uid, inode = _DIAG_MSG.unpack_from(reply)
    require(family == socket.AF_INET, 'peer_kernel_proof_unavailable')
    # Keep a returned row distinct from ENOENT. The exact handler can return
    # a listener or a closing socket despite idiag_states.
    if state == _TCP_ESTABLISHED:
        require(actual == endpoints and interface == 0, 'peer_kernel_proof_unavailable')
    return state, uid, inode


def _diag_tcp_supported(diag, port_id, deadline):
    # ENOENT on the client tuple is ambiguous: Linux returns it for both a
    # missing socket and a missing INET/TCP diagnostic handler. A zero-state
    # dump emits no rows and distinguishes those cases only on this slow path.
    kind, reply = _diag_exchange(diag, port_id, 2, deadline, _diag_request(0, bytes(48)), _NLM_F_DUMP)
    if kind in (_NLMSG_DONE, _NLMSG_ERROR) and reply == -errno.ENOENT:
        return False
    require(kind == _NLMSG_DONE and reply == 0, 'peer_kernel_proof_unavailable')
    return True


def _proc_tcp_peer(local, remote, client_inode, core_uid):
    wanted = ('0100007F:'+format(remote[1],'04X'), '0100007F:'+format(local[1],'04X'))
    own = wanted[::-1]
    rows = []
    client_seen = False
    for line in Path('/proc/net/tcp').read_text().splitlines()[1:]:
        fields = line.split()
        if len(fields) < 10 or fields[3] != '01':
            continue
        pair = tuple(fields[1:3])
        if pair == own and fields[9] == str(client_inode):
            client_seen = True
        if pair == wanted and fields[7] == str(core_uid):
            rows.append(fields[9])
    return int(rows[0]) if client_seen and len(rows) == 1 and rows[0] != '0' else None


def _tcp_peer_inode(local, remote, client_inode, core_uid, deadline):
    _proof_time_left(deadline)
    diag = _sock_diag_open()
    if diag is not None:
        with diag:
            diag.bind(_KERNEL)  # Auto-assigned unicast port, no multicast subscriptions.
            port_id, _ = diag.getsockname()
            client = _diag_tcp_row(diag, port_id, 1, deadline, local, remote)
            if client is not None:
                state, _, inode = client
                if state != _TCP_ESTABLISHED or not client_inode or inode != client_inode:
                    return None
                peer = _diag_tcp_row(diag, port_id, 2, deadline, remote, local)
                if peer is None:
                    return None
                state, uid, inode = peer
                return inode if state == _TCP_ESTABLISHED and uid == core_uid and inode else None
            if _diag_tcp_supported(diag, port_id, deadline):
                return None
    _proof_time_left(deadline)
    return _proc_tcp_peer(local, remote, client_inode, core_uid)


def protected(path,directory=False):
    path=Path(path)
    require(path.is_absolute() and path.resolve(strict=True)==path,'peer_path_alias')
    for item in (path,*path.parents):
        info=item.lstat()
        require(info.st_uid==0 and not info.st_mode&0o022 and not stat.S_ISLNK(info.st_mode),'peer_root_custody')
        require(item==path or stat.S_ISDIR(info.st_mode),'peer_ancestor_type')
    info=path.stat()
    require(stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode) and info.st_nlink==1,'peer_object_type')
    return path


def file_hash(fd):
    before=os.fstat(fd)
    require(stat.S_ISREG(before.st_mode) and 0<before.st_size<=MAX_EXECUTABLE,'peer_executable_bound')
    key=(before.st_dev,before.st_ino,before.st_size,before.st_mtime_ns,before.st_ctime_ns)
    with _HASH_LOCK:cached=_HASHES.get(key)
    if cached is not None:return cached
    digest=hashlib.sha256();offset=0
    while offset<before.st_size:
        raw=os.pread(fd,min(65536,before.st_size-offset),offset)
        require(raw,'peer_executable_short_read');digest.update(raw);offset+=len(raw)
    after=os.fstat(fd)
    require(key==(after.st_dev,after.st_ino,after.st_size,after.st_mtime_ns,after.st_ctime_ns),'peer_executable_changed')
    result=digest.hexdigest()
    with _HASH_LOCK:
        if len(_HASHES)>=64:_HASHES.clear()
        _HASHES[key]=result
    return result


def actor(pid):
    proc=Path('/proc',str(pid));fields=(proc/'stat').read_text().rsplit(') ',1)[1].split()
    status=(proc/'status').read_text().splitlines();uids=[x.split()[1:] for x in status if x.startswith('Uid:')]
    require(len(uids)==1 and len(uids[0])==4 and len(set(uids[0]))==1,'peer_process_uid')
    return {'pid':pid,'ppid':int(fields[1]),'start':int(fields[19]),'uid':int(uids[0][1])}


def validate_actor(value):
    fields={'pid','ppid','start','uid','exe_path','exe_device','exe_inode','exe_sha256'}
    require(type(value) is dict and set(value)==fields,'peer_actor_shape')
    require(all(type(value[x]) is int and value[x]>=0 for x in ('pid','ppid','start','uid','exe_device','exe_inode')) and
            value['pid']>1 and value['start']>0 and value['exe_inode']>0,'peer_actor_identity')
    require(type(value['exe_sha256']) is str and re.fullmatch('[0-9a-f]{64}',value['exe_sha256']),'peer_executable_pin')
    protected(value['exe_path'])


def descriptor(path,owner,source,host,port):
    require(os.geteuid()==0 and hasattr(os,'pidfd_open'),'peer_privileged_linux_required')
    path=protected(path);fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC)
    try:
        before=os.fstat(fd)
        require(before.st_uid==0 and stat.S_IMODE(before.st_mode)==0o400 and before.st_size<=MAX_DESCRIPTOR,'peer_descriptor_custody')
        raw=os.read(fd,MAX_DESCRIPTOR+1);after=os.fstat(fd)
        key=lambda x:(x.st_dev,x.st_ino,x.st_size,x.st_mtime_ns,x.st_ctime_ns)
        require(len(raw)<=MAX_DESCRIPTOR and key(before)==key(after)==key(path.stat()),'peer_descriptor_changed')
    finally:os.close(fd)
    def unique(items):
        out={}
        for key,value in items:require(key not in out,'peer_duplicate_key');out[key]=value
        return out
    value=json.loads(raw,object_pairs_hook=unique)
    require(type(value) is dict and set(value)=={'format','source_commit','owner_id','endpoint','boot_id','network_namespace','manager','core'},'peer_descriptor_shape')
    require(value['format']==FORMAT and value['source_commit']==source and value['owner_id']==owner and
            str(uuid.UUID(owner))==owner,'peer_descriptor_scope')
    require(value['endpoint']=={'host':host,'port':port} and host=='127.0.0.1','peer_endpoint_scope')
    require(value['boot_id']==Path('/proc/sys/kernel/random/boot_id').read_text().strip() and
            value['network_namespace']==os.readlink('/proc/self/ns/net'),'peer_boot_or_network_changed')
    validate_actor(value['manager']);validate_actor(value['core'])
    require(value['manager']['uid']==0 and value['core']['uid']>0 and
            value['core']['ppid']==value['manager']['pid'],'peer_original_manager_relation')
    return value


class Binding:
    def __init__(self,path,owner,source,host,port,timeout=1,deadline=None):
        self.descriptors=[];self.socket=None
        try:
            self.timeout=float(timeout)
            require(math.isfinite(self.timeout) and self.timeout>0,'peer_timeout_invalid')
            self.deadline=time.monotonic()+self.timeout
            if deadline is not None:
                deadline=float(deadline)
                require(math.isfinite(deadline),'peer_timeout_invalid')
                self.deadline=min(self.deadline,deadline)
            self.value=descriptor(path,owner,source,host,port)
            for name in ('manager','core'):
                self.descriptors.append(os.pidfd_open(self.value[name]['pid'],0))
            self.actors()
        except PeerError:self.close();raise
        except (OSError,ValueError,TypeError,KeyError):
            self.close();raise PeerError("peer_binding_unavailable") from None

    def actors(self):
        require(len(self.descriptors)==2,'peer_pidfd_required')
        require(not select.select(self.descriptors,[],[],0)[0],'peer_original_process_exited')
        for name in ('manager','core'):
            expected=self.value[name];current=actor(expected['pid'])
            require(all(current[x]==expected[x] for x in ('pid','ppid','start','uid')),'peer_actor_changed')
            require(os.readlink('/proc/'+str(current['pid'])+'/ns/net')==self.value['network_namespace'],'peer_actor_network_changed')
            pinned=protected(expected['exe_path']).stat()
            require((pinned.st_dev,pinned.st_ino)==(expected['exe_device'],expected['exe_inode']),'peer_executable_replaced')
            fd=os.open('/proc/'+str(current['pid'])+'/exe',os.O_RDONLY|os.O_CLOEXEC)
            try:
                actual=os.fstat(fd)
                require((actual.st_dev,actual.st_ino)==(pinned.st_dev,pinned.st_ino) and file_hash(fd)==expected['exe_sha256'],'peer_executable_changed')
            finally:os.close(fd)
        require(not select.select(self.descriptors,[],[],0)[0],'peer_original_process_exited')

    def verify(self,sock,wait=False):
        try:return self._verify(sock,wait)
        except PeerError:raise
        except (OSError,ValueError,TypeError,KeyError,struct.error):raise PeerError('peer_kernel_proof_unavailable') from None

    def _verify(self,sock,wait=False):
        # A live pidfd pins the process incarnation. Its executable, UID and
        # network namespace can still change, so bracket socket and FD evidence
        # with full identity checks. One check on a miss also anchors the retry.
        _proof_time_left(self.deadline)
        self.actors()
        _proof_time_left(self.deadline)
        require(sock is not None and sock.fileno()>=0,'peer_socket_missing')
        local,remote=sock.getsockname(),sock.getpeername()
        require(local[0]==remote[0]=='127.0.0.1' and remote[1]==self.value['endpoint']['port'],'peer_socket_endpoint')
        # The actual connected client socket is retained; a matching listener
        # cannot substitute for ownership of the accepted reverse connection.
        client_inode=os.fstat(sock.fileno()).st_ino
        core=self.value['core']
        while True:
            inode = _tcp_peer_inode(local, remote, client_inode, core['uid'], self.deadline)
            if inode is not None:
                _proof_time_left(self.deadline)
                if self._owns_socket(core['pid'], inode):
                    _proof_time_left(self.deadline)
                    self.actors()
                    _proof_time_left(self.deadline)
                    return
            require(wait and time.monotonic()<self.deadline,'peer_accepted_socket_not_original_core')
            self.actors()
            remaining = self.deadline - time.monotonic()
            require(remaining > 0, 'peer_accepted_socket_not_original_core')
            time.sleep(min(.005, remaining))
            require(time.monotonic()<self.deadline,'peer_accepted_socket_not_original_core')

    @staticmethod
    def _owns_socket(pid, inode):
        wanted = 'socket:[' + str(inode) + ']'
        with os.scandir('/proc/'+str(pid)+'/fd') as entries:
            for entry in entries:
                try:
                    if os.readlink(entry.path) == wanted:
                        return True
                except FileNotFoundError:
                    pass
        return False

    def close(self):
        for fd in self.descriptors:
            try:os.close(fd)
            except OSError:pass
        self.descriptors=[]


class Connection(http.client.HTTPConnection):
    def __init__(self,host,port,*,descriptor_path,owner,source,timeout,deadline=None):
        super().__init__(host,port,timeout=timeout)
        self.offered_bytes=False
        self.binding=Binding(descriptor_path,owner,source,host,port,timeout,deadline)

    def connect(self):
        try:
            super().connect();self.binding.verify(self.sock,wait=True)
        except BaseException:self.close();raise

    def send(self,data):
        require(self.sock is not None,'peer_reconnect_refused')
        # An incomplete kernel observation cannot authorize a send. Re-prove
        # this same connection within its original deadline; never reconnect
        # or offer bytes on an incomplete proof.
        self.binding.verify(self.sock,wait=True)
        # HTTPConnection sends headers and body through this method separately.
        # No cookie, CSRF or key byte leaves before this exact-connection check.
        self.offered_bytes=True
        return super().send(data)

    def close(self):
        super().close()
        if getattr(self,'binding',None) is not None:self.binding.close()
