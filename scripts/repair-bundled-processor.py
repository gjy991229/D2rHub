"""Install an existing d2r-audio-mod.exe as the bundled processor resource."""
import argparse
import hashlib
import json
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DESTINATION = ROOT / "src-tauri" / "processor" / "d2r-audio-mod.exe"
MANIFEST = DESTINATION.with_suffix(".json")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", help="Path to a built d2r-audio-mod.exe")
    args = parser.parse_args()

    source = Path(args.source).expanduser().resolve()
    if not source.is_file():
        print(f"[error] File not found: {source}", file=sys.stderr)
        return 1
    if source.read_bytes()[:2] != b"MZ":
        print(f"[error] Not a Windows executable: {source}", file=sys.stderr)
        return 1

    try:
        raw = subprocess.check_output([str(source), "capabilities", "--json"], text=True)
        capabilities = json.loads(raw)["capabilities"]
    except (OSError, subprocess.CalledProcessError, KeyError, json.JSONDecodeError) as error:
        print(f"[error] Cannot read processor capabilities: {error}", file=sys.stderr)
        return 1

    DESTINATION.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, DESTINATION)
    digest = hashlib.sha256(DESTINATION.read_bytes()).hexdigest()
    MANIFEST.write_text(
        json.dumps({"sha256": digest, "capabilities": capabilities}, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )
    print(f"Installed: {DESTINATION}")
    print(f"SHA-256:   {digest}")
    print(f"Manifest:  {MANIFEST}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
