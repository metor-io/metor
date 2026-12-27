"""Runs the samples under CPython to test their logic, not their ownership.

Fixed-width arithmetic and conversions wrap as in the compiler. A plain `int`
that does not fit traps here, where the compiler refuses the literal. The markers
erase, and slices copy, which no accepted program can observe.
"""

import ast
import builtins
import importlib.machinery
import math
import sys
import types
from dataclasses import dataclass
from typing import Annotated, dataclass_transform, get_args, get_origin

import annotationlib


class Trap(Exception):
    pass


def _int(name, lo, hi):
    span = hi - lo + 1

    def new(cls, x=0):
        if isinstance(x, float):
            x = 0 if math.isnan(x) else int(max(lo, min(x, hi)))
        elif type(x) is not int:
            x = (int(x) - lo) % span + lo
        if not lo <= x <= hi:
            raise Trap(f"{x} does not fit {name}")
        return int.__new__(cls, x)

    def keep(op):
        def method(self, o):
            if isinstance(o, float):
                raise TypeError(f"{name} and float do not mix")
            if type(o) is not int and type(o) not in (cls, bool):
                raise TypeError(f"{name} and {type(o).__name__} do not mix")
            return cls((getattr(int, op)(self, o) - lo) % span + lo)

        return method

    ops = ["add", "radd", "sub", "rsub", "mul", "rmul", "floordiv", "mod"]
    ops += ["and", "or", "xor", "lshift", "rshift"]
    body = {f"__{op}__": keep(f"__{op}__") for op in ops}
    size = span.bit_length() // 8
    body["from_le_bytes"] = staticmethod(lambda b: cls(_le(b, size, lo < 0)))
    body["__new__"] = new
    cls = type(name, (int,), body)
    return cls


def _le(b, size, signed):
    if len(b) != size:
        raise Trap(f"need {size} bytes, got {len(b)}")
    return int.from_bytes(bytes(b), "little", signed=signed)


class Tensor(tuple):
    def __class_getitem__(cls, _):
        return cls

    def __mul__(self, k):
        return Tensor(x * k for x in self)


class FixedList(list):
    CAPACITY = 2568  # erased generics: the one capacity the samples use

    def extend(self, xs):
        if len(self) + len(xs) > self.CAPACITY:
            return False
        super().extend(xs)
        return True

    def remove_prefix(self, n):
        del self[:n]


@dataclass_transform(kw_only_default=True)
class Frame:
    def __init_subclass__(cls):
        dataclass(kw_only=True)(cls)


class Ctx[S = None]:
    def __init__(self, state=None):
        self.state = state
        self.now = 0


class System:
    def __init__(self, body):
        self.body = body

    def __call__(self, **_):
        raise TypeError("calling a system builds a node; use `run` to step it")


class Run(Ctx):
    def __init__(self, system):
        self.body = system.body
        kind = next(iter(annotationlib.get_annotations(self.body).values()))
        while kind is not Ctx and get_origin(kind) is not Ctx:
            (kind,) = get_args(kind)  # unwraps `Mut[...]`
        super().__init__(*(state() for state in get_args(kind)))

    def __call__(self, **inputs):
        return self.body(self, **inputs)


def cross(a, b):
    return Tensor((a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]))


type Mut[T] = Annotated[T, "mut"]
type Own[T] = Annotated[T, "own"]
type Ref[T] = Annotated[T, "ref"]

NAMES = {
    **{f"i{n}": _int(f"i{n}", -(2 ** (n - 1)), 2 ** (n - 1) - 1) for n in (8, 16, 32, 64)},
    **{f"u{n}": _int(f"u{n}", 0, 2**n - 1) for n in (8, 16, 32, 64)},
    "usize": _int("usize", 0, 2**32 - 1),
    "f32": float,
    "f64": float,
    "Mut": Mut,
    "Own": Own,
    "Ref": Ref,
    "mut": lambda f: f,
    "own": lambda f: f,
    "Copy": object(),
    "derive": lambda *_: lambda cls: cls,
    "extern": lambda *_: lambda f: f,
    "message": lambda f: f,
    "Slice": list,
    "Array": Tensor,
    "FixedList": FixedList,
    "Tensor": Tensor,
    "Vec3": Tensor,
    "Quat": Tensor,
    "Mat6": Tensor,
    "eye": lambda: None,  # its size is erased, and no test reads a matrix
    "log": types.SimpleNamespace(info=lambda *_, **__: None),
    "vec3": lambda *v: Tensor(v),
    "quat": lambda *q: Tensor(q),
    "dot": lambda a, b: sum(x * y for x, y in zip(a, b)),
    "cross": cross,
    "clamp": lambda x, lo, hi: min(max(x, lo), hi),
    "sqrt": math.sqrt,
    "Frame": Frame,
    "State": Frame,
    "Ctx": Ctx,
    "system": System,
}
for _name, _value in NAMES.items():
    setattr(builtins, _name, _value)

sys.modules["metor"] = types.ModuleType("metor")
sys.modules["metor.testing"] = types.ModuleType("metor.testing")
sys.modules["metor.testing"].run = Run


class _Coerce(ast.NodeTransformer):
    """Turns `x: u8 = 0` into `x: u8 = u8(0)`, as the compiler types it."""

    def visit_AnnAssign(self, node):
        name = node.annotation.id if isinstance(node.annotation, ast.Name) else None
        cls = NAMES.get(name)
        if node.value and isinstance(cls, type) and issubclass(cls, int):
            node.value = ast.Call(ast.Name(name, ast.Load()), [node.value], [])
            ast.fix_missing_locations(node)
        return node


class _Loader(importlib.machinery.SourceFileLoader):
    def source_to_code(self, data, path, *, _optimize=-1):
        return compile(_Coerce().visit(ast.parse(data)), path, "exec")


sys.path_hooks.insert(0, importlib.machinery.FileFinder.path_hook((_Loader, [".py"])))
sys.path_importer_cache.clear()
