"""Makes the scripts importable from these tests (`import engines`, `import version`, ...).

pytest's importlib mode puts no folder on `sys.path`, so `scripts/` goes there.
"""

import sys
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]

sys.path.insert(0, str(SCRIPTS))
