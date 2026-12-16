import os
import platform

if platform.machine() in ("aarch64", "arm64"):
    os.environ.setdefault("OPENBLAS_CORETYPE", "ARMV8")

from cli.core import main

if __name__ == "__main__":
    main()
