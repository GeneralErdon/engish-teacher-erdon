"""Downloads one model, a repository or one file of it, into a Hugging Face cache folder, in a
process of its own.

`HfModelFiles` runs `python -m vt_api.adapters.model_download <model_id> <cache_dir> [--resume]`
with `HF_HUB_DISABLE_XET=1`, and ends the process to cancel the download.

**Without `--resume`** (Docker), `huggingface_hub.snapshot_download` does the work.

**With `--resume`** (the all-in-one app), the download continues what an earlier attempt left.
`huggingface_hub` 2.2 cannot: every attempt writes a new, uniquely named `.incomplete` file from
the start. So this worker lays out the cache itself, as `huggingface_hub` does:
1. it reads the main revision's commit;
2. for each file it appends to `blobs/<etag>.incomplete`, a fixed name, with an HTTP range
   request from the bytes already there;
3. it renames that to `blobs/<etag>`, links `snapshots/<commit>/<file>` to it (with
   `huggingface_hub`'s own helper, which copies where links are not allowed), and writes
   `refs/main`.

A full disk ends the worker with `EXIT_DISK_FULL`, so the api can say so.
"""

import os
import sys
from pathlib import Path
from urllib.parse import urlparse

import huggingface_hub
from huggingface_hub import HfApi, get_hf_file_metadata, hf_hub_url
from huggingface_hub.file_download import _create_symlink, http_get, repo_folder_name
from huggingface_hub.utils._headers import build_hf_headers

from vt_api.domain.speech import split_model_id

EXIT_DISK_FULL = 28
"""The worker's exit status when the disk filled up (ENOSPC's number)."""
RESUME = "--resume"
_ENOSPC = 28
_WINDOWS_DISK_FULL = 112  # ERROR_DISK_FULL


def main(argv: list[str]) -> int:
    resume = argv[-1:] == [RESUME]
    model_id, cache_dir = argv[:-1] if resume else argv
    if hasattr(os, "nice"):  # not on Windows
        os.nice(10)  # the conversation comes first
    repo_id, file = split_model_id(model_id)
    try:
        if resume:
            _download_resumable(repo_id, file, Path(cache_dir))
        elif file is None:
            huggingface_hub.snapshot_download(repo_id=repo_id, cache_dir=Path(cache_dir))
        else:  # one file of a repository whose files are separate models
            huggingface_hub.snapshot_download(
                repo_id=repo_id, cache_dir=Path(cache_dir), allow_patterns=[file]
            )
    except OSError as error:
        if not _disk_full(error):
            raise
        print(f"Not enough disk space: {error}", file=sys.stderr)
        return EXIT_DISK_FULL
    return 0


def _disk_full(error: OSError) -> bool:
    return error.errno == _ENOSPC or getattr(error, "winerror", None) == _WINDOWS_DISK_FULL


def _download_resumable(repo_id: str, only: str | None, cache_dir: Path) -> None:
    info = HfApi().model_info(repo_id)
    commit = info.sha
    if commit is None:  # pragma: no cover (the Hub always names the revision's commit)
        raise RuntimeError(f"Hugging Face names no commit for {repo_id}.")
    names = [only] if only is not None else [s.rfilename for s in info.siblings or []]
    storage = cache_dir / repo_folder_name(repo_id=repo_id, repo_type="model")
    headers = build_hf_headers()
    for name in names:
        pointer = storage / "snapshots" / commit / name
        if pointer.is_file():  # complete already (a link to its blob, or the file itself)
            continue
        url = hf_hub_url(repo_id, name, revision=commit)
        metadata = get_hf_file_metadata(url, headers=headers)
        if metadata.etag is None:  # pragma: no cover (the Hub always sends one)
            raise RuntimeError(f"Hugging Face sent no ETag for {repo_id}/{name}.")
        blob = storage / "blobs" / metadata.etag
        if not blob.is_file():
            blob.parent.mkdir(parents=True, exist_ok=True)
            partial = blob.with_name(blob.name + ".incomplete")
            if (
                partial.is_file()
                and metadata.size is not None
                and partial.stat().st_size > metadata.size
            ):
                partial.unlink()  # longer than the file: no range continues it (416)
            # A signed CDN or storage URL gets no Hugging Face credential, as the Hub client does.
            sent = (
                headers
                if urlparse(metadata.location).netloc == urlparse(url).netloc
                else {k: v for k, v in headers.items() if k.lower() != "authorization"}
            )
            with partial.open("ab") as out:  # what an earlier attempt wrote stays
                http_get(
                    metadata.location,
                    out,
                    resume_size=out.tell(),
                    headers=sent,
                    expected_size=metadata.size,
                )
            partial.replace(blob)
        pointer.parent.mkdir(parents=True, exist_ok=True)
        _create_symlink(str(blob), str(pointer), new_blob=True)
    refs = storage / "refs" / "main"
    refs.parent.mkdir(parents=True, exist_ok=True)
    refs.write_text(commit)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
