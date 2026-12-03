"""One download at a time through the one models folder (Task 8 ruling).

A running download shows in `ModelFiles.progress()`. The first-run queue downloads several
models in a row, and between two of them nothing downloads while the engines restart: it
reserves the folder for its whole run, so Settings → Voice and Local models start nothing
beside it. The reservation is kept by the folder object itself, which the three services share.
"""

import weakref

from vt_api.ports.speech import ModelFiles

_reserved: weakref.WeakKeyDictionary[ModelFiles, str] = weakref.WeakKeyDictionary()


def reserve(files: ModelFiles, owner: str) -> None:
    _reserved[files] = owner


def release(files: ModelFiles, owner: str) -> None:
    if _reserved.get(files) == owner:
        del _reserved[files]


def busy(files: ModelFiles) -> bool:
    """A download runs, or a queue holds the folder between two of its downloads."""
    return files.progress() is not None or files in _reserved
