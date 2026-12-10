"""Anchor package publication to the caller's output directory."""

from contextlib import contextmanager
import os
from pathlib import Path
import tempfile


@contextmanager
def atomic_output(output):
    """Yield a private staged path and publish it after a successful write."""
    name = output.name
    if name in ("", ".", ".."):
        raise ValueError("output must name a file")
    output.parent.mkdir(parents=True, exist_ok=True)
    parent = output.parent.resolve(strict=True)
    fd = os.open(parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        with tempfile.TemporaryDirectory(dir=parent) as scratch:
            scratch = Path(scratch)
            staged = scratch / "archive"
            scratch_fd = os.open(scratch.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            try:
                yield staged
                os.replace(staged.name, name, src_dir_fd=scratch_fd, dst_dir_fd=fd)
            finally:
                os.close(scratch_fd)
    finally:
        os.close(fd)
