"""Fixed Claude Deep service launcher, paused before any native or FD3 transfer.

The operator's package pins the Claude private configuration (host full access
only). The exact root manager captures this stopped process before Runtime may
wait for the provider writer; no request selects an executable or account.
"""
import ctypes
import dataclasses
import os
from pathlib import Path
import signal
import socket
import sys
from .contract import require
from .identity import provider_privileges
from .package import Package, conversation_workspace_paths


def catalog_warning(size):
    """Value-free host diagnostic; provider stderr stays closed as before."""
    try:
        import syslog
        syslog.syslog(syslog.LOG_WARNING,
                      f"orkestr Claude discarded commands_changed catalog bytes={size}")
    except (ImportError, OSError):
        pass  # Optional logging must not turn discarded metadata into lost work.


def conversation_workspace(config, beta, cwd):
    """The working directory Runtime launched this turn in.

    Runtime starts the launcher in the window's Claude workspace: the
    configured one, or the conversation's operator-pinned directory from
    beta.json `conversation_workspaces` (host full access only, the same rule
    as Codex Deep/Fast). No other directory is ever accepted.
    """
    cwd = str(cwd)
    if cwd == str(config.workspace):
        return config
    pinned = beta.get("conversation_workspaces", {})
    require(config.host_full_access is not None and "host_full_access" in beta
            and type(pinned) is dict and cwd in conversation_workspace_paths(beta), "claude_conversation_workspace")
    selected = dataclasses.replace(config, workspace=Path(cwd))
    selected.validate()  # Absolute, canonical, existing directory.
    return selected


def main(root):
    pump = None
    effort = None
    try:
        package = Package(root)
        provider_privileges(package)
        require(os.geteuid() == package.uid and package.claude is not None, "claude_broker_identity")
        sys.path.insert(0, str(package.root / "broker"))
        from protocol import PROTOCOL, Failure, Refused
        from transport import Pump
        from reaping import REAPED_EXIT
        from claude_connector import ClaudeConfiguration
        from claude_protocol import ClaudeChannel
        from claude_quota import QuotaSink
        from claude_telemetry import ClaudeAnswerEffort, effort_environment
        from startup_diagnostics import StderrCapture, report_failure
        fresh = ["open-owned-session", "--protocol", PROTOCOL]
        resumed = ["resume-owned-session", "--protocol", PROTOCOL]
        require(sys.argv[1:] in (fresh, resumed), "claude_broker_operation")

        def stop(_number, _frame):
            raise Refused("owned selected Claude stopped", Failure.SIGNAL)
        signal.signal(signal.SIGTERM, stop)
        signal.signal(signal.SIGINT, stop)
        parent = os.getppid()
        libc = ctypes.CDLL(None, use_errno=True)
        require(parent > 1 and libc.prctl(1, signal.SIGKILL, 0, 0, 0) == 0
                and os.getppid() == parent, "broker_parent_death")
        config = ClaudeConfiguration.load(package.root / "claude-private.json")
        from .identity import launch_context
        preferences=launch_context()['preferences'] if package.identity_split else None
        require((config.managed_host is not None and package.identity_split) or
                (config.host_full_access is not None and not package.identity_split), "claude_host_profile_required")
        if package.identity_split:
            from .managed_host import selected_workspace
            config = dataclasses.replace(config, workspace=Path(selected_workspace(package, config.workspace, "claude")))
            from .resource_projects import git_environment
            config = dataclasses.replace(config,managed_host=git_environment(package,config.managed_host))
            config.validate()
        else:
            config = conversation_workspace(config, package.beta, os.getcwd())
        with socket.socket(fileno=3) as handoff:
            require(handoff.family == socket.AF_UNIX and handoff.type == socket.SOCK_STREAM,
                    "private_writer_endpoint")
            handoff.getpeername()
            # The owned root manager captures our original pidfd, then continues us.
            os.kill(os.getpid(), signal.SIGSTOP)
            if sys.argv[1:] == resumed:
                if package.identity_split:
                    from .managed_resume import receive
                else:
                    from claude_bootstrap import receive
                session = config.resumed_session(receive(config),launch_preferences=preferences)  # One-use FD4.
            else:
                session = config.new_session(launch_preferences=preferences)
            from .native_io import capture as capture_native_io
            session.native_io = capture_native_io(package)
            from .managed_advertisement import claude_options
            session.managed_mcp_options=claude_options(package)
            if session.managed_mcp_options:
                original_environment=session.environment
                session.environment=lambda:{**original_environment(),'MCP_TOOL_TIMEOUT':'330000'}
            environment = config.managed_host or config.host_full_access
            if (environment.get("ORKESTR_CLAUDE_FOOTER_EFFORT") == "1"
                    and not any(key.startswith("OTEL_") for key in environment)):
                observer = ClaudeAnswerEffort(str(session.native))
                try:
                    endpoint = observer.start()
                except (OSError, RuntimeError):
                    pass  # Failure to collect metadata must not block a turn.
                else:
                    effort = observer
                    native_environment = session.environment
                    session.environment = lambda: effort_environment(native_environment(), endpoint)
            pump = Pump(session, ClaudeChannel(session, catalog_warning=catalog_warning,
                        quota_observer=QuotaSink.optional(package, config), effort_observer=effort),
                        handoff=handoff, diagnostics=True, stderr_capture=StderrCapture())
            pump.run()
            if pump.parent_eof and pump.child is not None and pump.reaped:
                return REAPED_EXIT
        return 0
    except Exception:
        sys.stderr.write("selected Claude service broker refused; reconcile uncertain delivery\n")
        if pump is not None:
            def emit(message):
                import syslog
                syslog.syslog(syslog.LOG_ERR, message)
            report_failure(pump, sys.argv[1:] == resumed, emit)
        code = pump.failure_exit if pump is not None else 2
        return code if type(code) is int and 80 <= code <= 217 else 2
    finally:
        if effort is not None:
            effort.close()
