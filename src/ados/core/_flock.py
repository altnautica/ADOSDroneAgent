"""Non-blocking whole-file advisory locks that also work on Windows.

On POSIX this is ``flock(2)`` with ``LOCK_NB``, the lock the native writers
take on the same files. On Windows, which has no ``flock``, it is an
``msvcrt.locking`` byte-range lock on byte 0; Windows has no shared mode, so
a shared request takes the exclusive lock. Windows is a development host only:
there is no native writer to interoperate with there.

Contention raises :class:`BlockingIOError` on every platform. Any other
failure raises the underlying :class:`OSError`.
"""

from __future__ import annotations

import sys

__all__ = ["try_lock", "unlock"]

if sys.platform == "win32":
    import errno
    import msvcrt
    import os

    def _at_start(fd: int) -> None:
        os.lseek(fd, 0, os.SEEK_SET)

    def try_lock(fd: int, shared: bool) -> None:
        """Take the lock without waiting; raise ``BlockingIOError`` if held."""
        del shared  # Windows byte-range locks have no shared mode.
        _at_start(fd)
        try:
            msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
        except OSError as exc:
            if exc.errno in (errno.EACCES, errno.EDEADLOCK):
                raise BlockingIOError(errno.EAGAIN, "lock is held") from exc
            raise

    def unlock(fd: int) -> None:
        """Release a lock taken by :func:`try_lock`."""
        _at_start(fd)
        msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)

else:
    import fcntl

    def try_lock(fd: int, shared: bool) -> None:
        """Take the lock without waiting; raise ``BlockingIOError`` if held."""
        fcntl.flock(fd, (fcntl.LOCK_SH if shared else fcntl.LOCK_EX) | fcntl.LOCK_NB)

    def unlock(fd: int) -> None:
        """Release a lock taken by :func:`try_lock`."""
        fcntl.flock(fd, fcntl.LOCK_UN)
