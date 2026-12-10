"""Anchor package publication to the caller's output directory."""

from contextlib import contextmanager
import os


@contextmanager
def output_directory(output):
    name = output.name
    if name in ("", ".", ".."):
        raise ValueError("output must name a file")
    output.parent.mkdir(parents=True, exist_ok=True)
    parent = output.parent.resolve(strict=True)
    fd = os.open(parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        yield parent, name, fd
    finally:
        os.close(fd)
