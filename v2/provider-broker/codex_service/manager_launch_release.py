"""Launch-handle release for windows the manager no longer holds.

The launcher keeps one handle per launched broker and drops it only once the
release check proves that broker's original tree gone. That check looked the
window up in `manager.windows`. Reconcile and retire remove a window from that
map right after proving its whole owned tree reaped, so a handle whose broker
the launcher had not yet seen exit stayed behind for the rest of the
manager's life: its record kept state `spawned`, and every later close failed
`Launcher.close()` (`managed_launch_children_not_reaped`), reported
`managed_launch_cleanup` and ended the service with clean_shutdown false.

A window removed that way already carries a stronger proof than the per-broker
one (every original identity of the window reaped), so its remaining handles
count as released. The proof is remembered only while a handle still names
the window.
"""


def remembered(manager):
    """Windows removed after a full-tree release proof that still have handles."""
    windows = getattr(manager, 'released_launch_windows', None)
    if windows is None:
        windows = manager.released_launch_windows = set()
    return windows


def released(manager, window_id, generation, broker):
    """Whether the launch handle of `broker` in this window may be dropped."""
    window = manager.windows.get(window_id)
    if window is not None:
        return window.generation == generation and window.children.released_broker(broker)
    return (window_id, generation) in remembered(manager)


def forget_window(manager, window):
    """Remove a window whose owned tree reconcile or retire just proved reaped."""
    launcher = getattr(manager, 'launcher', None)
    with manager.guard:
        manager.windows.pop(window.window, None)
        if launcher is not None and any(
                handle.window == window.window and handle.generation == window.generation
                for handle in launcher.children.values()):
            remembered(manager).add((window.window, window.generation))
    window.children.close()


def prune(manager):
    """Forget proofs no remaining launch handle refers to."""
    launcher = getattr(manager, 'launcher', None)
    windows = remembered(manager)
    if launcher is None:
        windows.clear()
        return
    windows.intersection_update(
        (handle.window, handle.generation) for handle in launcher.children.values())
