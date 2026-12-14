"""Keep relative imports in the checkout that supplied the entry point."""
from contextlib import contextmanager
from importlib.machinery import ModuleSpec
import os
from pathlib import Path
import sys
from types import ModuleType


def _local_package(name, folder, siblings):
    package = sys.modules.get(name)
    origin = getattr(package, "__file__", None)
    if origin and Path(origin).resolve().parent != folder:
        return False
    # Namespace packages follow sys.path, even when their children stay cached.
    first = next(iter(getattr(package, "__path__", ())), None)
    if not first or Path(first).resolve() != folder:
        return False
    for sibling in siblings:
        key = f"{name}.{sibling}"
        if key in sys.modules:
            source = getattr(sys.modules[key], "__file__", None)
            if not source or Path(source).resolve().parent != folder:
                return False
    return True


@contextmanager
def sibling_imports(namespace, *siblings):
    source = Path(namespace["__file__"]).resolve()
    folder = source.parent
    name, spec = namespace["__package__"], namespace["__spec__"]
    if name and getattr(spec, "parent", None) == name and _local_package(name, folder, siblings):
        yield
        return

    private = "_orbis_tools_" + os.fsencode(folder).hex()
    package = ModuleType(private)
    package.__path__ = [str(folder)]
    sys.modules.setdefault(private, package)
    # Python uses spec.parent for relative imports. Reload needs the original name.
    namespace["__package__"] = private
    namespace["__spec__"] = ModuleSpec(f"{private}.{source.stem}", loader=None)
    try:
        yield
    finally:
        namespace["__package__"], namespace["__spec__"] = name, spec
