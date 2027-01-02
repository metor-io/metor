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
from typing import Annotated, Self, dataclass_transform, get_args, get_origin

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


class Array(tuple):
    def __class_getitem__(cls, _):
        return cls

    def __mul__(self, k):
        return Array(x * k for x in self)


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


class State:
    def __init_subclass__(cls):
        if "__init__" not in vars(cls):
            dataclass(kw_only=True)(cls)


def export(what):
    return what if callable(what) else export


class System:
    def __init__(self, body):
        self.body = body

    def __call__(self, *_, **__):
        raise TypeError("calling a system builds a node; use `run` to step it")


class Run:
    def __init__(self, system):
        self.body = system.body
        self.now = NAMES["Timestamp"](0)
        self.state = None
        self.given = {}
        for name, kind in annotationlib.get_annotations(self.body).items():
            while (args_of := get_args(kind)) and get_origin(kind) in (mut, own):
                (kind,) = args_of
            if kind is NAMES["Timestamp"]:
                self.given[name] = lambda: self.now
            elif isinstance(kind, type) and issubclass(kind, State):
                self.state = kind()
                self.given[name] = lambda: self.state

    def __call__(self, **inputs):
        return self.body(**{name: get() for name, get in self.given.items()}, **inputs)


@dataclass(kw_only=True)
class Quat:
    x: float
    y: float
    z: float
    w: float


def cross(a, b):
    return Array((a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]))


type mut[T] = Annotated[T, "mut"]
type own[T] = Annotated[T, "own"]
type new[T] = Annotated[T, "new"]
type ref[T] = Annotated[T, "ref"]

NAMES = {
    **{f"i{n}": _int(f"i{n}", -(2 ** (n - 1)), 2 ** (n - 1) - 1) for n in (8, 16, 32, 64)},
    **{f"u{n}": _int(f"u{n}", 0, 2**n - 1) for n in (8, 16, 32, 64)},
    "usize": _int("usize", 0, 2**32 - 1),
    "f32": float,
    "f64": float,
    "mut": mut,
    "own": own,
    "new": new,
    "ref": ref,
    "Self": Self,
    "Copy": object(),
    "borrow": lambda x: x,
    "derive": lambda *_: lambda cls: cls,
    "extern": lambda *_: lambda f: f,
    "Slice": list,
    "Array": Array,
    "FixedList": FixedList,
    "Vec3": Array,
    "Quat": Quat,
    "Mat6": Array,
    "eye": lambda: None,  # its size is erased, and no test reads a matrix
    "log": types.SimpleNamespace(info=lambda *_, **__: None),
    "vec3": lambda *v: Array(v),
    "dot": lambda a, b: sum(x * y for x, y in zip(a, b)),
    "cross": cross,
    "clamp": lambda x, lo, hi: min(max(x, lo), hi),
    "Timestamp": _int("Timestamp", -(2**63), 2**63 - 1),
    "export": export,
}
for _name, _value in NAMES.items():
    setattr(builtins, _name, _value)

sys.modules["metor"] = types.ModuleType("metor")
sys.modules["metor.testing"] = types.ModuleType("metor.testing")
sys.modules["metor.testing"].run = Run
sys.modules["metor.fsw"] = types.ModuleType("metor.fsw")
sys.modules["metor.fsw"].system = System
sys.modules["metor.fsw"].Frame = Frame
sys.modules["metor.fsw"].State = State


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
