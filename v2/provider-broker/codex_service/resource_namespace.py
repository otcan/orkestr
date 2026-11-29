"""Root-only private mount setup before full Package validation and UID drop.

Original credential data is never read or copied. Existing Root process/child
custody owns the namespace; there is no service, general command or RPC port.
"""
import ctypes
import json
import os
from pathlib import Path
import stat
import uuid

from codex_bounded.trust import protected,private,process
from .contract import Refused,require
from .resource_contract import load,validate,selection,encoded,open_source,DIRECTORIES,READONLY
from .resource_receipt import ns,receipt_path,mount_id,verify,checked_source,FORMAT
from .resource_probe import denied

CLONE_NEWNS=0x20000
# The one activation this process holds (its manager), for a running rebind.
_ACTIVE=None


def rebind_rotated_auth():
    """Attach Codex's replaced credential afresh in this process's namespace."""
    require(_ACTIVE is not None,'resource_auth_rotated')
    return _ACTIVE.rebind_auth()


def target(ctx,row):
    root=private(ctx['provider_home'],ctx['executor_uid'],True)
    relative=Path(row['target']).relative_to(root)
    fd=os.open(root,os.O_PATH|os.O_DIRECTORY|os.O_NOFOLLOW|os.O_CLOEXEC)
    try:
        for index,part in enumerate(relative.parts):
            directory=index+1<len(relative.parts) or row['kind'] in DIRECTORIES
            try:child=os.open(part,os.O_PATH|os.O_NOFOLLOW|os.O_CLOEXEC,dir_fd=fd)
            except FileNotFoundError:
                if directory:os.mkdir(part,0o700,dir_fd=fd)
                else:
                    created=os.open(part,os.O_CREAT|os.O_EXCL|os.O_WRONLY|os.O_NOFOLLOW|os.O_CLOEXEC,0o600,dir_fd=fd)
                    os.close(created)
                os.chown(part,ctx['executor_uid'],ctx['executor_gid'],dir_fd=fd,follow_symlinks=False)
                child=os.open(part,os.O_PATH|os.O_NOFOLLOW|os.O_CLOEXEC,dir_fd=fd)
            info=os.fstat(child)
            require(info.st_uid==ctx['executor_uid'] and stat.S_IMODE(info.st_mode)==(0o700 if directory else 0o600)
                and (stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode) and info.st_nlink==1),
                'resource_target_custody')
            if index+1==len(relative.parts):return fd,child,part
            os.close(fd);fd=child
    except BaseException:
        os.close(fd);raise


class Activation:
    def __init__(self,selected,ctx):
        self.selected=selected;self.ctx=ctx;self.original=None;self.mounted=[];self.receipt=None;self.receipt_identity=None
        self.homes=[];self.sources=[];self.source_inodes=[];self.projects=[]

    def __enter__(self):
        if self.selected is None:return self
        try:return self.activate()
        except BaseException:
            self.__exit__(None,None,None);raise

    def activate(self):
        require(os.geteuid()==0,'resource_namespace_root')
        doc=validate(load(self.selected),self.ctx)
        require(doc['receipt_directory']==self.selected['receipt_directory'],'resource_receipt_binding')
        self.doc=doc
        # Original home permissions never change. Before any private sparse
        # projection, verify the fresh executor lacks real host traversal.
        for home in doc['source_homes']:
            f=open_source(home['path'],home.get('uid',doc['source_owner_uid']),True,doc['source_homes'])
            try:
                info=os.fstat(f)
                require((info.st_dev,info.st_ino,info.st_uid,info.st_gid)==
                    (home['device'],home['inode'],home.get('uid',doc['source_owner_uid']),home['gid']),
                    'resource_source_home_changed')
            except BaseException:os.close(f);raise
            self.homes.append(dict(home,uid=home.get('uid',doc['source_owner_uid']),fd=f))
        denied(self.ctx['executor_uid'],self.ctx['executor_gid'],
            [{'path':h['path'],'operation':'traverse_home'} for h in doc['source_homes']])
        for row in doc['resources']:
            source=checked_source(row,self.homes,process(os.getpid()),doc['source_homes'])
            try:
                from .resource_mount import clone_source
                self.sources.append(clone_source(source))
                self.source_inodes.append(os.fstat(source).st_ino)
            finally:os.close(source)
        from .resource_projects import prepare
        self.projects=prepare(self.ctx,doc)
        directory=Path(self.selected['receipt_directory'])
        if not directory.exists():
            protected(directory.parent,True);directory.mkdir(mode=0o750)
            os.chown(directory,0,self.ctx['executor_gid']);directory.chmod(0o750)
        protected(directory,True)
        require(directory.stat().st_gid==self.ctx['executor_gid'] and directory.stat().st_mode&0o777==0o750,
                'resource_receipt_directory')
        self.original=os.open('/proc/self/ns/mnt',os.O_RDONLY|os.O_CLOEXEC)
        parent=ns('mnt');libc=ctypes.CDLL(None,use_errno=True)
        require(libc.unshare(CLONE_NEWNS)==0,'resource_unshare')
        require(libc.mount(None,b'/',None,(1<<18)|(1<<14),None)==0,'resource_private_propagation')
        from .resource_projects import install
        projected=install(self.ctx,doc,self.projects,self.mounted)
        targets=[]
        for row,source,inode in zip(doc['resources'],self.sources,self.source_inodes):
            parentfd,placeholder,name=target(self.ctx,row)
            try:
                from .resource_mount import attach
                attach(source,placeholder,row['uid'],row['gid'],self.ctx['executor_uid'],
                       self.ctx['executor_gid'],row['kind'] in READONLY,row['kind']!='toolchain',tree=source)
                mounted=os.open(name,os.O_PATH|os.O_NOFOLLOW|os.O_CLOEXEC,dir_fd=parentfd)
                self.mounted.append(mounted)
                selected_target={'target':row['target'],'mount_id':mount_id(mounted)}
                if row['kind']=='codex_auth':selected_target['source_inode']=inode
                targets.append(selected_target)
            finally:
                os.close(parentfd);os.close(placeholder)
        checks=[{'path':str(self.ctx['home']),'operation':'read'},*doc['denials'],
                *[{'path':row['source'],'operation':'read'} for row in doc['resources']
                  if row['kind']=='agent_timer_grants']]
        denied(self.ctx['executor_uid'],self.ctx['executor_gid'],checks)
        denied(self.ctx['authority_uid'],self.ctx['authority_gid'],[
            {'path':row['target'],'operation':'read'} for row in doc['resources'] if row['kind'] not in READONLY])
        denied(self.ctx['authority_uid'],self.ctx['authority_gid'],[
            {'path':row['path'],'operation':'read'} for row in projected]+
            [{'path':row['workspace'],'operation':'read'} for row in self.ctx.get('native_workspaces',[])])
        value=dict(format=FORMAT,contract=doc,creator=process(os.getpid()),namespace=ns('mnt'),
                   parent_namespace=parent,user_namespace=ns('user'),targets=targets,home_lookups=self.homes,projects=projected)
        self.receipt=receipt_path(self.selected)
        fd=os.open(self.receipt,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW|os.O_CLOEXEC,0o440)
        try:
            os.fchown(fd,0,self.ctx['executor_gid']);os.fchmod(fd,0o440)
            with os.fdopen(fd,'wb',closefd=False) as out:
                out.write(encoded(value));out.flush();os.fsync(fd)
            self.receipt_identity=(os.fstat(fd).st_dev,os.fstat(fd).st_ino)
        finally:os.close(fd)
        verify(self.selected,self.ctx)
        global _ACTIVE
        _ACTIVE=self
        return self

    def rebind_auth(self):
        """Codex refreshed its login by replacing auth.json, so the target still
        shows the replaced inode, now unlinked. Attach the current source in its
        place after the same source checks as activation (a restart does exactly
        this), then record the fresh inode and mount in a new receipt. The
        caller verifies the namespace again afterwards."""
        require(os.geteuid()==0 and self.receipt is not None,'resource_auth_rotated')
        doc=self.doc
        indexes=[i for i,row in enumerate(doc['resources']) if row['kind']=='codex_auth']
        require(len(indexes)==1,'resource_auth_rotated')
        index=indexes[0];row=doc['resources'][index]
        value=self._receipt_value()
        current=value['targets'][index]
        require(current.get('target')==row['target'],'resource_target_binding')
        f=os.open(row['target'],os.O_PATH|os.O_NOFOLLOW|os.O_CLOEXEC)
        try:
            meta=os.fstat(f)
            require((meta.st_dev,meta.st_ino)==(row['device'],current['source_inode'])
                    and mount_id(f)==current['mount_id'] and meta.st_nlink==0,'resource_auth_rotated')
            replaced=[fd for fd in self.mounted if mount_id(fd)==current['mount_id']]
            require(len(replaced)==1,'resource_auth_rotated')
            source=checked_source(row,self.homes,process(os.getpid()),doc['source_homes'])
            try:
                from .resource_mount import attach,clone_in
                fresh=os.fstat(source).st_ino
                # The source is reachable only through the original namespace.
                tree=clone_in(self.original,source)
            finally:os.close(source)
            # The fresh mount goes beneath the checked, replaced one (`f`),
            # which is then detached: the target never shows the empty
            # placeholder; open descriptors keep the replaced file until closed.
            try:
                attach(tree,f,row['uid'],row['gid'],self.ctx['executor_uid'],self.ctx['executor_gid'],
                       row['kind'] in READONLY,row['kind']!='toolchain',tree=tree,beneath=True)
            except BaseException as error:
                # Replaced again since it was checked: an unlinked file takes
                # no mount. Nothing changed; the caller's next pass attaches
                # the newest one.
                again=isinstance(error,Refused) and os.fstat(tree).st_nlink==0
                os.close(tree)
                if again:return False
                raise
        finally:os.close(f)
        previous,self.sources[index]=self.sources[index],tree
        libc=ctypes.CDLL(None,use_errno=True)
        if libc.umount2(('/proc/self/fd/'+str(replaced[0])).encode(),2)!=0:
            # A refresh that replaced the fresh file in the meantime detached
            # the mount on top of it already; any other failure keeps it on top.
            probe=os.open(row['target'],os.O_PATH|os.O_NOFOLLOW|os.O_CLOEXEC)
            try:require(mount_id(probe)==mount_id(tree),'resource_unmount')
            finally:os.close(probe)
        self.mounted.remove(replaced[0]);os.close(replaced[0])
        os.close(previous)  # the replaced mount's clone no longer pins the old file
        mounted=os.open(row['target'],os.O_PATH|os.O_NOFOLLOW|os.O_CLOEXEC)
        self.mounted.append(mounted)
        view=os.fstat(mounted)
        # Another refresh may already have replaced this file too (nlink 0):
        # record what is mounted, so the caller's next verify reports it
        # rotated and the rebind runs again.
        require((view.st_dev,view.st_ino,view.st_uid,view.st_gid)==
                (row['device'],fresh,self.ctx['executor_uid'],self.ctx['executor_gid'])
                and view.st_nlink<=1,'resource_auth_rotated')
        denied(self.ctx['authority_uid'],self.ctx['authority_gid'],[{'path':row['target'],'operation':'read'}])
        targets=list(value['targets'])
        targets[index]=dict(current,mount_id=mount_id(mounted),source_inode=view.st_ino)
        self._replace_receipt(dict(value,targets=targets))
        return True

    def _receipt_value(self):
        fd=os.open(protected(self.receipt),os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC)
        try:
            info=os.fstat(fd)
            require((info.st_dev,info.st_ino)==self.receipt_identity and info.st_size<=262144,
                    'resource_receipt_custody')
            raw=os.read(fd,262145)
            require(len(raw)==info.st_size,'resource_receipt_custody')
            return json.loads(raw)
        finally:os.close(fd)

    def _replace_receipt(self,value):
        """Same custody as the first receipt; readers see the old or the new one."""
        directory=self.receipt.parent
        temporary=directory/('.'+self.receipt.name+'.'+uuid.uuid4().hex)
        fd=os.open(temporary,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW|os.O_CLOEXEC,0o440)
        try:
            try:
                os.fchown(fd,0,self.ctx['executor_gid']);os.fchmod(fd,0o440)
                with os.fdopen(fd,'wb',closefd=False) as out:
                    out.write(encoded(value));out.flush();os.fsync(fd)
                identity=(os.fstat(fd).st_dev,os.fstat(fd).st_ino)
            finally:os.close(fd)
            os.replace(temporary,self.receipt)
        except BaseException:
            try:temporary.unlink()
            except FileNotFoundError:pass
            raise
        folder=os.open(directory,os.O_RDONLY|os.O_DIRECTORY|os.O_CLOEXEC)
        try:os.fsync(folder)
        finally:os.close(folder)
        self.receipt_identity=identity

    def __exit__(self,*_):
        if self.selected is None:return
        global _ACTIVE
        if _ACTIVE is self:_ACTIVE=None
        errors=[]
        if self.receipt is not None:
            try:
                info=self.receipt.lstat()
                if self.receipt_identity is not None and (info.st_dev,info.st_ino)==self.receipt_identity:self.receipt.unlink()
            except FileNotFoundError:pass
            except BaseException:errors.append('resource_receipt_cleanup')
        libc=ctypes.CDLL(None,use_errno=True)
        for fd in reversed(self.mounted):
            if libc.umount2(('/proc/self/fd/'+str(fd)).encode(),2)!=0:errors.append('resource_unmount')
            os.close(fd)
        self.mounted=[]
        if self.original is not None:
            if libc.setns(self.original,CLONE_NEWNS)!=0:errors.append('resource_namespace_restore')
            os.close(self.original);self.original=None
        for fd in [*self.sources,*[h['fd'] for h in self.homes],*[p[k] for p in self.projects for k in ('fd','tree')]]:
            os.close(fd)
        self.sources=[];self.source_inodes=[];self.homes=[];self.projects=[]
        require(not errors,'resource_cleanup')
