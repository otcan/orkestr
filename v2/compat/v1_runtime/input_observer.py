"""Supervise an optional host input observer outside the dispatch threads."""
import os
from pathlib import Path
import subprocess
import sys
import threading

RESTART_DELAY_S = 10
CHECK_INTERVAL_S = 1
STOP_TIMEOUT_S = 2


def run(stop, executable):
    while not stop.is_set():
        child = None
        try:
            child = subprocess.Popen(
                [executable], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL, env={"PATH": "/usr/bin:/bin"}, cwd="/",
            )
            while child.poll() is None and not stop.wait(CHECK_INTERVAL_S):
                pass
        except OSError:
            pass
        finally:
            if child is not None and child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=STOP_TIMEOUT_S)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
        if not stop.is_set():
            print("orkestr-v2-wa-adapter input_observer_exited", file=sys.stderr, flush=True)
            stop.wait(RESTART_DELAY_S)


def start(stop):
    executable = os.environ.get("ORKESTR_V2_INPUT_OBSERVER")
    if not executable:
        return None
    if not Path(executable).is_absolute():
        print("orkestr-v2-wa-adapter input_observer_path_invalid", file=sys.stderr, flush=True)
        return None
    thread = threading.Thread(target=run, args=(stop, executable), name="input-observer", daemon=True)
    thread.start()
    return thread
