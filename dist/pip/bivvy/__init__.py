"""Bivvy CLI - Cross-language development environment setup automation."""

import platform
import subprocess
import sys
import tarfile
import urllib.request
from pathlib import Path

__version__ = "1.2.0"

BINARY_DIR = Path(__file__).parent / "bin"
BINARY_NAME = "bivvy.exe" if sys.platform == "win32" else "bivvy"
BINARY_PATH = BINARY_DIR / BINARY_NAME
VERSION_PATH = BINARY_DIR / ".version"
GITHUB_REPO = "bivvy-dev/bivvy"


def get_platform() -> str:
    """Get the platform string for downloads."""
    system = platform.system().lower()
    machine = platform.machine().lower()

    os_map = {"darwin": "darwin", "linux": "linux", "windows": "windows"}
    arch_map = {"x86_64": "x64", "amd64": "x64", "arm64": "arm64", "aarch64": "arm64"}

    os_name = os_map.get(system)
    arch_name = arch_map.get(machine)

    if not os_name or not arch_name:
        raise RuntimeError(f"Unsupported platform: {system}-{machine}")

    return f"{os_name}-{arch_name}"


def download_binary() -> None:
    """Download the bivvy binary for the current platform."""
    plat = get_platform()
    url = f"https://github.com/{GITHUB_REPO}/releases/download/{__version__}/bivvy-{plat}.tar.gz"

    print(f"Downloading bivvy from {url}")

    BINARY_DIR.mkdir(parents=True, exist_ok=True)
    temp_path = BINARY_DIR / f"{BINARY_NAME}.new"

    with urllib.request.urlopen(url) as response:  # noqa: S310
        with tarfile.open(fileobj=response, mode="r:gz") as tar:
            extracted = False
            for member in tar.getmembers():
                if member.name == "bivvy" or member.name.endswith("/bivvy"):
                    source = tar.extractfile(member)
                    if source is None:
                        continue
                    with open(temp_path, "wb") as dest:
                        dest.write(source.read())
                    extracted = True
                    break
            if not extracted:
                raise RuntimeError("Archive did not contain a bivvy binary")

    if sys.platform != "win32":
        temp_path.chmod(0o755)

    temp_path.replace(BINARY_PATH)
    VERSION_PATH.write_text(__version__, encoding="utf-8")

    print("bivvy installed successfully")


def ensure_binary() -> Path:
    """Ensure the binary exists and matches the installed package version."""
    installed_version = (
        VERSION_PATH.read_text(encoding="utf-8").strip() if VERSION_PATH.exists() else None
    )
    if not BINARY_PATH.exists() or installed_version != __version__:
        download_binary()
    return BINARY_PATH


def main() -> None:
    """Run the bivvy binary."""
    binary = ensure_binary()
    result = subprocess.run([str(binary), *sys.argv[1:]], check=False)
    sys.exit(result.returncode)


if __name__ == "__main__":
    main()
