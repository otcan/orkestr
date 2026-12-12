"""Closed immutable always-on package. Never inspect account credential bytes."""
from pathlib import Path
import os
import re
import stat

from codex_bounded.configuration import BROKER, ISOLATION, MODULES, HOSTS
from codex_bounded.trust import digest, metadata, private, protected, system_dependency
from .contract import identifier, require
from .identity import FIELDS as IDENTITY_FIELDS, bind as bind_identity

MAX_RUNTIME_WINDOWS = 12
from .role_profiles import ROLE_FILES, bind as bind_roles

MODULES_SERVICE = ("__init__.py", "contract.py", "ledger.py", "budget.py", "custody.py",
                   "channel.py", "package.py", "ownership.py", "egress.py", "manager.py", "manager_shutdown.py", "manager_launch_release.py", "manager_uncertain.py", "resource_contract.py", "resource_namespace.py", "resource_receipt.py", "resource_probe.py", "resource_mount.py", "resource_projects.py", "resource_timers.py",
                   "server_child.py", "manager_service_peer.py", "broker.py", "profile.py", "entry.py", "role_profiles.py",
                   "claude_broker.py", "identity.py", "launch.py", "launch_child.py", "proxy.py", "attachment_exports.py",
                   "password_recovery.py", "managed_resume.py", "managed_host.py", "native_io.py", "desk_operations.py", "desk_anchor.py", "provider_login.py", "provider_login_files.py", "provider_login_anchor.py",
    "workspace_custody.py", "workspace_setup.py", "workspace_environment.py", "workspace_cgroup.py", "workspace_anchor.py", "workspace_command.py", "workspace_ops.py", "workspace_acl.py",
                   "managed_ingress.py", "managed_journal.py", "managed_budget.py", "managed_workers.py", "managed_worker_reply.py", "managed_control.py", "managed_client.py", "managed_native.py", "managed_runs.py",
                   "managed_socket_owner.py", "managed_http.py", "managed_advertisement.py", "managed_capabilities.py", "managed_context.py",
                   "qualification.py", "qualification_publish.py", "fast_sampler.py", "fast_sample_kernel.py", "fast_sample_evidence.py")
# Shared with the server and packager: room for many per-conversation
# command profiles.
MAX_BETA_CONFIG_BYTES = 262144
MAX_ADDITIONAL_WORKSPACE_EXEC = 128


def conversation_workspace_paths(beta):
    """Normalize only the closed operator-pinned workspace entries.

    Runtime separately checks foreign ownership against the named service UID
    ACL. Provider selection cannot introduce another working directory.
    """
    paths = []
    for value in beta.get("conversation_workspaces", {}).values():
        if type(value) is dict:
            require(set(value) == {"path", "shared"} and value["shared"] is True,
                    "conversation_workspaces")
            value = value["path"]
        require(type(value) is str and value.startswith("/") and value != "/" and "\0" not in value
                and not value.endswith("/") and len(value) <= 4096
                and all(part not in ("", ".", "..") for part in value.split("/")[1:]),
                "conversation_workspaces")
        paths.append(value)
    return tuple(paths)


FILES = {"server", "native", "manager.py", "launcher.py", "service.json", "profile.json", "beta.json"}
FILES |= {"broker/" + name for name in BROKER}
FILES |= {"isolation/" + name for name in ISOLATION}
FILES |= {"codex_bounded/" + name for name in MODULES}
FILES |= {"codex_service/" + name for name in MODULES_SERVICE}
# Service-only broker modules beside the shared bounded BROKER set.
SERVICE_BROKER = ("codex_quota.py",)
FILES |= {"broker/" + name for name in SERVICE_BROKER}
# Host full access only: Codex starts its code-mode host (every dynamic tool
# call, for example orkestr_workspace_exec) from the native's own directory.
# Pinned beside the native; the sandboxed provider forbids subprocesses.
CODE_MODE_HOST = "codex-code-mode-host"
HOST_FILES = {CODE_MODE_HOST}
# Optional per-conversation Claude Deep runtime (operator host full access).
CLAUDE_BROKER = ("claude_connector.py", "claude_protocol.py", "claude_control.py",
                 "claude_policy.py", "claude_telemetry.py", "claude_quota.py", "claude_resume.py", "claude_bootstrap.py",
                 "startup_diagnostics.py")
CLAUDE_FILES = {"launcher-claude.py", "claude-private.json"} | {"broker/" + name for name in CLAUDE_BROKER}
# Keep source modules identical across provider configurations so code evidence
# remains bound to the same bytes. Launchers, accounts and runtime bindings stay
# optional and are still required together by _bind_claude.
SERVICE_BROKER += CLAUDE_BROKER
FILES |= {"broker/" + name for name in CLAUDE_BROKER}
DEPENDENCIES = ("/usr/bin/python3", "/usr/bin/bwrap", "/usr/bin/prlimit",
                "/etc/ssl/certs/ca-certificates.crt")


LIVE_MAP_ENV = "ORKESTR_V2_LIVE_MAP"
# The Codex quota projection file the server's parallel Deep gate reads.
CODEX_QUOTA_FILE_ENV = "ORKESTR_V2_CODEX_QUOTA_FILE"
# Private V1 desktop lease broker client file (0600, service user); the server
# validates and reads it, the package never does.
PROVIDER_QUOTA_ENV = "ORKESTR_V2_PROVIDER_QUOTA_CONFIG"
DESKTOP_BROKER_ENV = "ORKESTR_V2_DESKTOP_BROKER_CONFIG"
# Private durable-timer scheduler config (0600, service user; names the machine
# token file). The server validates and reads it, the package never does.
TIMER_CONFIG_ENV = "ORKESTR_V2_TIMER_CONFIG"
GOAL_COMPLETION_PILOT_ENV = "ORKESTR_V2_GOAL_COMPLETION_PILOT"
# Read-only V1 chat icon directory (operator-granted read access only).
V1_CHAT_ICONS_ENV = "ORKESTR_V2_V1_CHAT_ICONS_DIR"
# Private "New WhatsApp chat" file (adapter token, owner numbers); the server
# validates and reads it, the package never does.
WHATSAPP_CHATS_ENV = "ORKESTR_V2_WHATSAPP_CHATS_CONFIG"
# Local-only request metrics (Prometheus text and JSON) on the loopback port
# after the API port. The public proxy only forwards the API port; a busy
# metrics port is logged by the server and never blocks startup.
METRICS_BIND_ENV = "ORKESTR_V2_METRICS_BIND"
# One structured journal line per request (route template, status, timings).
ACCESS_LOG_ENV = "ORKESTR_V2_ACCESS_LOG"


def live_map_path(value):
    """Optional operator-selected live-map JSON. Read-only by the server; never package input."""
    require(type(value) is str and value.startswith("/") and 1 < len(value) <= 4096
            and "\0" not in value and ".." not in Path(value).parts
            and not any(ord(c) < 32 for c in value), "live_map_path")
    return value



def trusted_origin(origin):
    """The browser origin the server trusts: https, or plain http on loopback.

    Plain http is accepted for 127.0.0.1 only: the server's own port, or
    another loopback port the owner publishes (ORKESTR_PUBLIC_URL in Docker).
    """
    loopback = type(origin) is str and re.fullmatch(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})", origin)
    require(type(origin) is str and (origin.startswith("https://") or
            bool(loopback) and int(loopback.group(1)) <= 65535) and len(origin) <= 512
            and not any(ord(c) < 33 for c in origin) and not origin.endswith("/"), "trusted_origin")
    return origin


class Package:
    def __init__(self, root, expected=None):
        self.root = protected(root, True)
        manifest_path = protected(self.root / "manifest.json")
        if expected is not None:
            require(digest(manifest_path) == expected, "manifest_pin")
        manifest = metadata(manifest_path, 1024 * 1024)
        require(set(manifest) == {"format", "source_commit", "files", "dependencies", "ui"}
                and manifest["format"] == "orkestr-v2-codex-service-package-v1"
                and type(manifest["source_commit"]) is str
                and re.fullmatch(r"[0-9a-f]{40}", manifest["source_commit"]), "package_format")
        require(type(manifest["files"]) is dict and set(manifest["files"]) - HOST_FILES in
                (FILES, FILES | ROLE_FILES, FILES | CLAUDE_FILES, FILES | ROLE_FILES | CLAUDE_FILES),
                "package_inventory")
        ui = manifest["ui"]
        require(type(ui) is dict and 0 < len(ui) <= 10000 and "index.html" in ui, "ui_inventory")
        for name in ui:
            require(type(name) is str and 0 < len(name) <= 512 and not name.startswith("/")
                    and all(part not in ("", ".", "..") for part in name.split("/"))
                    and "\\" not in name, "ui_path")
        pinned = {**manifest["files"], **{"ui/" + name: value for name, value in ui.items()}}
        self.inventory = frozenset(pinned) | {"manifest.json"}
        self.verify_inventory()
        for name, value in pinned.items():
            require(type(value) is str and re.fullmatch(r"[0-9a-f]{64}", value)
                    and digest(protected(self.root / name)) == value, "package_hash")
        dependencies = {str(Path(name).resolve(strict=True)) for name in DEPENDENCIES}
        require(type(manifest["dependencies"]) is dict and set(manifest["dependencies"]) == dependencies,
                "dependency_inventory")
        for name, value in manifest["dependencies"].items():
            # OS-managed: custody, never bytes (see trust.system_dependency).
            require(type(value) is str and re.fullmatch(r"[0-9a-f]{64}", value), "dependency_hash")
            system_dependency(name)
        self.manifest = manifest
        self.runtime = metadata(self.root / "service.json")
        self.profile = metadata(self.root / "profile.json")
        self.beta = metadata(self.root / "beta.json", MAX_BETA_CONFIG_BYTES)
        if "resource_namespace" in self.runtime:
            from .resource_receipt import verify_package
            verify_package(self)
        self._bind()
        bind_roles(self)
        self._bind_attachment_export()

    def verify_inventory(self):
        """Recheck closed inventory and custody; never import or repair files."""
        # Check ancestry once, then every entry without following aliases. Each
        # checked directory is Root-owned and has no non-Root writer, so a
        # caller cannot replace a descendant between these observations.
        protected(self.root, True)
        actual = set()
        pending = [(self.root, "")]
        while pending:
            directory, prefix = pending.pop()
            with os.scandir(directory) as entries:
                for entry in entries:
                    info = entry.stat(follow_symlinks=False)
                    require(not stat.S_ISLNK(info.st_mode), "package_alias")
                    require(info.st_uid == 0 and not info.st_mode & 0o022,
                            "package_custody")
                    relative = prefix + entry.name
                    if stat.S_ISDIR(info.st_mode):
                        pending.append((entry.path, relative + "/"))
                    else:
                        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1,
                                "package_file")
                        actual.add(relative)
        require(actual == self.inventory, "unexpected_package_file")

    def _bind(self):
        value = self.runtime
        require(set(value) - IDENTITY_FIELDS - {"resource_namespace", "agent_timer_grants", "qualification_record", "operator_recovery", "desk_login", "managed_operations", "managed_limits", "managed_workers", "managed_worker_execution_budget_ms", "password_rotation_ready", "attachment_export_dir", "live_map", "desktop_broker", "provider_quota", "timer_config", "goal_completion_pilot", "v1_chat_icons_dir", "whatsapp_chats", "claude_quota_projection", "codex_quota_projection", "metrics_port", "trusted_loopback_proxy"} == {"format", "uid", "gid", "owner_id", "conversation_id", "home",
                "bootstrap_file", "ledger_directory", "endpoint_directory", "port", "trusted_origin"}
                and value["format"] == "orkestr-v2-codex-service-v1", "service_format")
        require("password_rotation_ready" not in value or type(value["password_rotation_ready"]) is bool,
                "password_rotation_readiness")
        require(type(value.get("trusted_loopback_proxy", False)) is bool, "trusted_loopback_proxy")
        if "operator_recovery" in value:
            from .password_recovery import configuration as recovery_configuration
            recovery_configuration(value["operator_recovery"])
        if "qualification_record" in value:
            from .qualification import check_path
            check_path(value["qualification_record"], value["home"], self.root)
        self.live_map = live_map_path(value["live_map"]) if "live_map" in value else None
        self.desktop_broker = (live_map_path(value["desktop_broker"])
                               if "desktop_broker" in value else None)
        self.provider_quota = (live_map_path(value["provider_quota"])
                               if "provider_quota" in value else None)
        self.timer_config = (live_map_path(value["timer_config"])
                             if "timer_config" in value else None)
        self.goal_completion_pilot = (identifier(value["goal_completion_pilot"])
                                      if "goal_completion_pilot" in value else None)
        self.v1_chat_icons_dir = (live_map_path(value["v1_chat_icons_dir"])
                                  if "v1_chat_icons_dir" in value else None)
        self.whatsapp_chats = (live_map_path(value["whatsapp_chats"])
                               if "whatsapp_chats" in value else None)
        projection = value.get("codex_quota_projection")
        # Shape only: the broker's own quota sink keeps all custody checks.
        # The server only reads this file, and fails closed when it cannot.
        self.codex_quota_file = (live_map_path(str(Path(projection["directory"]) / "codex.json"))
                                 if type(projection) is dict and type(projection.get("directory")) is str
                                 and projection["directory"].startswith("/") else None)
        require(all(type(value[k]) is int and 0 < value[k] < 2**31 for k in ("uid", "gid")),
                "service_identity")
        require(type(value["port"]) is int and 1024 <= value["port"] <= 65535, "service_port")
        # Optional explicit loopback metrics port (default: port + 1). The OSS
        # container needs it: its proxy already listens on port + 1.
        require("metrics_port" not in value or (type(value["metrics_port"]) is int
                and 1024 <= value["metrics_port"] <= 65535 and value["metrics_port"] != value["port"]),
                "service_metrics_port")
        self.owner, self.conversation = identifier(value["owner_id"]), identifier(value["conversation_id"])
        identity = bind_identity(value)
        self.identity_split = identity["split"]
        require('agent_timer_grants' not in value or
                self.identity_split and 'resource_namespace' in value,
                'resource_timer_namespace_required')
        self.authority_uid, self.authority_gid = identity["authority_uid"], identity["authority_gid"]
        self.executor_uid, self.executor_gid = identity["executor_uid"], identity["executor_gid"]
        if 'managed_operations' in value:
            require(self.identity_split and value['managed_operations'] is True,'managed_split_configuration')
        if 'managed_limits' in value:
            # Tunes the managed admission defaults; it can never remove a bound.
            require(value.get('managed_operations') is True,'managed_limits_configuration')
            from .managed_budget import limits as managed_limits
            managed_limits(value['managed_limits'])
        if 'managed_workers' in value:
            require(self.identity_split and value.get('managed_operations') is True
                    and value['managed_workers'] is True,'managed_workers_configuration')
        if 'managed_worker_execution_budget_ms' in value:
            require(value.get('managed_workers') is True and type(value['managed_worker_execution_budget_ms']) is int
                    and 30000<=value['managed_worker_execution_budget_ms']<=3600000,'managed_worker_budget_configuration')
        if 'desk_login' in value:
            selected=value['desk_login']
            require(self.identity_split and type(selected) is dict and set(selected)=={'path','sha256'} and
                    type(selected['sha256']) is str and re.fullmatch('[0-9a-f]{64}',selected['sha256']),
                    'desk_operator_configuration')
            live_map_path(selected['path'])
            if os.geteuid()==0:protected(selected['path'])
        # Existing broker/profile paths keep uid/gid as explicit executor aliases.
        self.uid, self.gid = self.executor_uid, self.executor_gid
        if self.identity_split and os.geteuid() == self.executor_uid:
            from .identity import receive_launch_context
            receive_launch_context(self)
        self.home = self.private(value["home"], self.authority_uid, True)
        self.data = self.private(self.home / "data", self.authority_uid, True)
        self.provider_home = self.private(identity["provider_home"], self.executor_uid, True)
        self.private(value["bootstrap_file"], self.authority_uid)
        if self.identity_split:
            # These external server configurations contain broad bridge tokens
            # or name private credential files. Their bytes are not package
            # inputs and must never be read/hashed by an executor or packager.
            # Root verifies custody before any authority or native launch;
            # the server then validates its configuration/credential schema.
            for path in (self.desktop_broker,self.provider_quota,self.timer_config,self.whatsapp_chats):
                if path is not None:self.private(path,self.authority_uid)
        self.ledger_directory = protected(value["ledger_directory"], True)
        require(stat.S_IMODE(self.ledger_directory.stat().st_mode) == 0o700, "ledger_mode")
        endpoints = protected(value["endpoint_directory"], True)
        self.control = endpoints / "control.sock"
        self.endpoint = endpoints / "egress.sock"
        require(max(len(bytes(self.control)), len(bytes(self.endpoint))) < 100, "endpoint_bound")
        trusted_origin(value["trusted_origin"])
        beta = self.beta
        require(set(beta) - {"roles", "legacy_companions", "workspace_exec", "additional_workspace_exec", "max_active_windows",
                             "window_max_minutes", "conversation_window_max_minutes",
                             "host_full_access", "managed_host", "claude", "conversation_workspaces", "provider_routing", "codex_default_model", "identity_split", "deploy_maintenance_marker",
                             "release_interruption_dir", "native_attach_dir"} == {"schema_version", "owner_id", "conversation_id", "manager_socket",
                "launcher", "launcher_sha256", "workspace", "namespace", "supervisor_key"}
                and type(beta["schema_version"]) is int and beta["schema_version"] == 1,
                "beta_format")
        require(type(beta.get("legacy_companions", False)) is bool, "beta_legacy_companions")
        if "deploy_maintenance_marker" in beta:
            marker = Path(live_map_path(beta["deploy_maintenance_marker"]))
            require(str(marker) == beta["deploy_maintenance_marker"]
                    and self.home not in (marker, *marker.parents), "maintenance_marker_path")
            protected(marker.parent, True)
        if "release_interruption_dir" in beta:
            # ORK-792: Core binds this Root directory at startup; it must exist under Root custody.
            directory = Path(live_map_path(beta["release_interruption_dir"]))
            require(str(directory) == beta["release_interruption_dir"]
                    and self.home not in (directory, *directory.parents), "release_interruption_path")
            protected(directory, True)
        if "native_attach_dir" in beta:
            # Core binds this Root directory of native-attach holds at startup.
            directory = Path(live_map_path(beta["native_attach_dir"]))
            require(str(directory) == beta["native_attach_dir"]
                    and self.home not in (directory, *directory.parents), "native_attach_path")
            protected(directory, True)
        if self.identity_split:
            require("host_full_access" not in beta,
                    "split_privileged_or_advanced_mode_unsupported")
            require(beta.get("identity_split") == {"authority_uid": self.authority_uid,
                    "executor_uid": self.executor_uid, "shared_gid": self.gid}, "beta_identity_binding")
        else:
            require("identity_split" not in beta, "beta_identity_binding")
        require(beta["owner_id"] == self.owner and beta["conversation_id"] == self.conversation
                and beta["manager_socket"] == str(self.control)
                and beta["launcher"] == str(self.root / "launcher.py")
                and beta["launcher_sha256"] == digest(self.root / "launcher.py"), "beta_binding")
        for key in ("namespace", "supervisor_key"):
            require(type(beta[key]) is str and re.fullmatch(r"[A-Za-z0-9_.:-]{1,128}", beta[key]), "beta_key")
        if "max_active_windows" in beta:
            # Runtime's owner-wide capacity; the ledger's own ceiling stays above it.
            require(type(beta["max_active_windows"]) is int
                    and 0 < beta["max_active_windows"] <= MAX_RUNTIME_WINDOWS, "beta_window_capacity")
        from .managed_host import validate as validate_managed_host
        validate_managed_host(self)
        if "host_full_access" in beta:
            access = beta["host_full_access"]
            require(type(access) is dict and set(access) <= {"providers", "environment", "environment_files"}
                    and type(access.get("environment_files", [])) is list
                    and len(access.get("environment_files", [])) <= 8
                    and all(type(f) is str and f.startswith("/") and "\0" not in f and ".." not in Path(f).parts
                            for f in access.get("environment_files", []))
                    and type(access.get("providers", True)) is bool
                    and type(access.get("environment")) is dict
                    and {"HOME", "PATH"} <= set(access["environment"])
                    and all(type(k) is str and type(v) is str and "\0" not in k + v
                            for k, v in access["environment"].items()), "host_full_access")
        if "conversation_workspaces" in beta:
            # Per-conversation Deep/Fast working directories, host full access only.
            table = beta["conversation_workspaces"]
            require(type(table) is dict and 0 < len(table) <= 128 and ("host_full_access" in beta or "managed_host" in beta)
                    and all(type(k) is str and re.fullmatch(
                        r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", k)
                        for k in table), "conversation_workspaces")
            conversation_workspace_paths(beta)
        additional = beta.get("additional_workspace_exec", [])
        # Further conversations' projects: same closed shape and the same
        # command profile kind (one tool schema for every Worker broker).
        require(type(additional) is list and len(additional) <= MAX_ADDITIONAL_WORKSPACE_EXEC
                and (not additional or "workspace_exec" in beta), "workspace_exec_config")
        for command in ([beta["workspace_exec"]] if "workspace_exec" in beta else []) + additional:
            require(type(command) is dict and set(command) - {"trusted","project_owner_uid"} == {"conversation_id",
                    "project_id", "workspace", "allowed_roots", "protected_roots", "cgroup_root",
                    "toolchain_root"} and "roles" in beta, "workspace_exec_config")
            # Runtime validates the trusted profile's fields, limits and overlaps.
            require(type(command.get("trusted", {})) is dict, "workspace_exec_trusted")
            identifier(command["conversation_id"])
            identifier(command["project_id"])
            require(type(command["workspace"]) is str and command["allowed_roots"] == [command["workspace"]]
                    and type(command["protected_roots"]) is list and command["protected_roots"],
                    "workspace_exec_roots")
            for path in [command["workspace"], command["cgroup_root"], command["toolchain_root"],
                         *command["protected_roots"]]:
                require(type(path) is str and path.startswith("/") and len(path) <= 4096
                        and "\0" not in path and ".." not in Path(path).parts,
                        "workspace_exec_path")
            require(("trusted" in command) == ("trusted" in beta["workspace_exec"]), "workspace_exec_trusted")
        scopes = [(c["conversation_id"], c["project_id"]) for c in
                  ([beta["workspace_exec"]] if "workspace_exec" in beta else []) + additional]
        require(len({c for c, _ in scopes}) == len({p for _, p in scopes}) == len(scopes), "workspace_exec_scope")
        if self.identity_split and scopes:
            from .workspace_setup import Projects
            Projects(self) if os.geteuid()==0 else None
        profile = self.profile
        require(set(profile) == {"format", "native", "auth_file", "state_root", "workspace",
                "egress_socket", "supervisor", "hosts"}
                and profile["format"] == "orkestr-v2-codex-isolated-v2", "selected_profile_format")
        require(profile["native"] == str(self.root / "native") and
                profile["supervisor"] == str(self.root / "isolation/supervisor.py") and
                profile["hosts"] == list(HOSTS) and profile["egress_socket"] == str(self.endpoint)
                and profile["workspace"] == beta["workspace"], "profile_binding")
        workspace = self.private(profile["workspace"], self.uid, True)
        account = self.private(profile["state_root"], self.uid, True)
        auth = self.private(profile["auth_file"], self.uid)  # Metadata only; NEVER digest/read.
        require(auth.name == "auth.json", "canonical_auth_reference")
        for a, b in ((workspace, self.home), (account, self.home), (workspace, account),
                     (auth, workspace), (auth, account), (auth, self.home),
                     (self.ledger_directory, self.home), (endpoints, self.home)):
            require(a != b and a not in b.parents and b not in a.parents, "state_scope_overlap")
        for name in ("server", "native", "manager.py", "launcher.py"):
            require((self.root / name).stat().st_mode & 0o111, "executable_required")
        access = beta.get("managed_host", beta.get("host_full_access"))
        host_providers = type(access) is dict and access.get("providers", True) is True
        packaged = CODE_MODE_HOST in self.manifest["files"]
        # Host natives need their code-mode host; nothing else may carry one.
        require(packaged == host_providers, "code_mode_host_inventory")
        if packaged:
            require((self.root / CODE_MODE_HOST).stat().st_mode & 0o111, "executable_required")
        self._bind_claude(account, auth)

    def _bind_claude(self, codex_account, codex_auth):
        """Optional Claude Deep runtime. Paths only: never read account bytes."""
        self.claude = None
        files = CLAUDE_FILES <= set(self.manifest["files"])
        require(files == ("claude" in self.beta), "claude_inventory")
        if not files:
            return
        selected = self.beta["claude"]
        launcher = self.root / "launcher-claude.py"
        require(type(selected) is dict and set(selected) - {"fast"} == {"launcher", "launcher_sha256", "workspace", "default"}
                and type(selected.get("fast", False)) is bool
                and selected["launcher"] == str(launcher)
                and selected["launcher_sha256"] == digest(launcher)
                and type(selected["default"]) is bool
                and launcher.stat().st_mode & 0o111, "claude_launcher_binding")
        private_config = metadata(self.root / "claude-private.json")
        access_key="managed_host" if self.identity_split else "host_full_access"
        require(type(private_config) is dict and set(private_config) == {"executable", "account",
                "workspace", "home", "temporary", access_key}
                and private_config["workspace"] == selected["workspace"]
                and type(private_config[access_key]) is dict, "claude_profile")
        paths = {key: Path(private_config[key]) for key in ("executable", "account", "workspace",
                                                            "home", "temporary")}
        if self.identity_split:
            access=private_config[access_key]
            environment=access.get('environment')
            require(set(access)=={'environment'} and type(environment) is dict and
                    {'HOME','PATH'}<=set(environment) and len(environment)<=256 and
                    environment['HOME']==str(paths['home']) and
                    environment.get('TMPDIR',str(paths['temporary']))==str(paths['temporary']) and
                    all(type(k) is str and type(v) is str and k and '=' not in k and
                        '\0' not in k+v and len(v)<=16384 for k,v in environment.items()) and
                    not {'ANTHROPIC_API_KEY','ANTHROPIC_AUTH_TOKEN','CLAUDE_CODE_OAUTH_TOKEN',
                         'CLAUDE_CONFIG_DIR'}&set(environment),'managed_claude_environment')
        require(all(p.is_absolute() and '..' not in p.parts for p in paths.values()),"claude_profile_paths")
        if not self.identity_split or os.geteuid() in (0,self.executor_uid):
            require(all(p.resolve(strict=True)==p for p in paths.values()),"claude_profile_paths")
        if self.identity_split:
            if os.geteuid()==0:
                # Root validates the native before any provider input. The
                # executor validates only its scoped profile/state; it must
                # never probe the authority's private home or bootstrap.
                require(protected(paths['executable']).stat().st_mode&0o111,
                        'claude_executable_required')
            for key,p in paths.items():
                if key!='executable':self.private(p,self.uid,True)
        workspace = self.private(paths["workspace"], self.uid, True)
        state = [self.private(paths[key], self.uid, True) for key in ("home", "temporary")]
        for a in [workspace, *state]:
            for b in [self.home, self.root, self.ledger_directory, codex_account, codex_auth]:
                require(a != b and a not in b.parents and b not in a.parents, "claude_scope_overlap")
        self.claude = selected

    def _bind_attachment_export(self):
        self.attachment_export_dir = None
        if 'attachment_export_dir' not in self.runtime:
            return
        from .attachment_exports import bind
        forbidden = [self.root, self.home, self.provider_home, self.ledger_directory,
                     self.control.parent, Path(self.runtime['bootstrap_file'])]
        for profile in self.role_profiles.values():
            value = metadata(profile)
            forbidden.extend(Path(value[k]) for k in ('workspace', 'state_root', 'auth_file'))
        forbidden.extend(Path(value) for value in conversation_workspace_paths(self.beta))
        for command in ([self.beta['workspace_exec']] if 'workspace_exec' in self.beta else []) + self.beta.get('additional_workspace_exec', []):
            forbidden.append(Path(command['workspace']))
        if self.claude:
            value = metadata(self.root / 'claude-private.json')
            forbidden.extend(Path(value[k]) for k in ('account', 'workspace', 'home', 'temporary'))
        self.attachment_export_dir = bind(self.runtime['attachment_export_dir'],
                                         self.authority_uid, self.gid, forbidden)

    def private(self, value, uid, directory=False):
        if not self.identity_split or os.geteuid() in (0, uid):
            return private(value, uid, directory)
        # The root manager has checked all external custody before starting the
        # authoritative server or issuing a one-use executor launch capsule.
        # Foreign private credentials must remain unreadable from this role.
        from .identity import launch_context
        require(os.geteuid() == self.authority_uid or
                (os.geteuid() == self.executor_uid and launch_context() is not None),
                "split_role_view")
        path = Path(value)
        require(path.is_absolute() and not any(p in ("..", ".") for p in path.parts),
                "split_private_path")
        return path

    def metrics_port(self):
        if "metrics_port" in self.runtime:
            return self.runtime["metrics_port"]
        return self.runtime["port"] + 1 if self.runtime["port"] < 65535 else None

    def environment(self):
        return {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "HOME": str(self.home if getattr(self, "identity_split", False) else self.provider_home),
                "ORKESTR_V2_HOME": str(self.data), "ORKESTR_V2_BIND": f"127.0.0.1:{self.runtime['port']}",
                "ORKESTR_V2_BETA_CONFIG": str(self.root / "beta.json"),
                "ORKESTR_V2_UI_DIST": str(self.root / "ui"),
                "ORKESTR_V2_ORIGIN": self.runtime["trusted_origin"],
                **({"ORKESTR_TRUST_PROXY_HEADERS": "1", "ORKESTR_TRUSTED_PROXY_IPS": "127.0.0.1"}
                   if self.runtime.get("trusted_loopback_proxy") else {}),
                **({'ORKESTR_V2_DESK_LOGIN_ENABLED':'1'} if 'desk_login' in self.runtime else {}),
                **({'ORKESTR_V2_MANAGED_OPERATIONS_ENABLED':'1'} if self.runtime.get('managed_operations') else {}),
                **({'ORKESTR_V2_MANAGED_WORKERS_ENABLED':'1'} if self.runtime.get('managed_workers') else {}),
                **({'ORKESTR_V2_MANAGED_WORKER_EXECUTION_BUDGET_MS':str(self.runtime['managed_worker_execution_budget_ms'])}
                   if 'managed_worker_execution_budget_ms' in self.runtime else {}),
                **({"ORKESTR_V2_PASSWORD_ROTATION_READY": "1" if self.runtime["password_rotation_ready"] else "0"}
                   if "password_rotation_ready" in self.runtime else {}),
                ACCESS_LOG_ENV: "quiet",
                **({"ORKESTR_V2_ATTACHMENT_EXPORT_DIR": str(self.attachment_export_dir)}
                   if getattr(self, "attachment_export_dir", None) is not None else {}),
                **({METRICS_BIND_ENV: f"127.0.0.1:{self.metrics_port()}"}
                   if self.metrics_port() is not None else {}),
                **({LIVE_MAP_ENV: self.live_map} if self.live_map else {}),
                **({DESKTOP_BROKER_ENV: self.desktop_broker}
                   if getattr(self, "desktop_broker", None) else {}),
                **({PROVIDER_QUOTA_ENV: self.provider_quota}
                   if getattr(self, "provider_quota", None) else {}),
                **({TIMER_CONFIG_ENV: self.timer_config}
                   if getattr(self, "timer_config", None) else {}),
                **({GOAL_COMPLETION_PILOT_ENV: self.goal_completion_pilot}
                   if getattr(self, "goal_completion_pilot", None) else {}),
                **({WHATSAPP_CHATS_ENV: self.whatsapp_chats}
                   if getattr(self, "whatsapp_chats", None) else {}),
                **({V1_CHAT_ICONS_ENV: self.v1_chat_icons_dir}
                   if getattr(self, "v1_chat_icons_dir", None) else {}),
                **({CODEX_QUOTA_FILE_ENV: self.codex_quota_file}
                   if getattr(self, "codex_quota_file", None) else {})}
