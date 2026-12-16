"""Project the picker metadata from the Deep Codex account's cached catalog."""
import json
import os
from pathlib import Path
import re
import stat

from codex_bounded.trust import Refused as TrustRefused, metadata
from .contract import Refused
from .profile import host_codex_home

MAX_CACHE_BYTES = 8 * 1024**2
MODEL = re.compile(r"[A-Za-z0-9._:-]{1,120}")
EFFORTS = {"none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"}


def models(package):
    try:
        access = package.beta.get("managed_host", package.beta.get("host_full_access"))
        if isinstance(access, dict) and access.get("providers", True) is True:
            home = host_codex_home(access["environment"])
        else:
            home = Path(metadata(package.role_profiles["deep"])["state_root"])
        return read_models(home / "models_cache.json", package.uid)
    except (OSError, ValueError, KeyError, TypeError, RecursionError, Refused, TrustRefused):
        return []


def read_models(path, uid):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != uid or info.st_size > MAX_CACHE_BYTES:
            return []
        raw = stream.read(MAX_CACHE_BYTES + 1)
    if len(raw) > MAX_CACHE_BYTES:
        return []
    cache = json.loads(raw)
    entries = cache.get("models") if isinstance(cache, dict) else None
    if not isinstance(entries, list):
        return []
    result = {}
    for model in entries:
        if not isinstance(model, dict) or model.get("visibility") != "list":
            continue
        slug = model.get("slug")
        levels = model.get("supported_reasoning_levels")
        if not isinstance(slug, str) or not MODEL.fullmatch(slug) or not isinstance(levels, list):
            continue
        efforts = [level.get("effort") for level in levels if isinstance(level, dict)]
        result.setdefault(slug, list(dict.fromkeys(
            effort for effort in efforts if isinstance(effort, str) and effort in EFFORTS)))
        # Manager replies also carry a scoped window receipt and fit an 8 KiB frame.
        if len(result) == 30:
            break
    return [{"id": slug, "efforts": efforts} for slug, efforts in result.items()]
