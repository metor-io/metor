"""Runs dialect programs under CPython, to say what they should do.

Nothing here is shared with the compiler. CPython decides the order in which
things happen, and what each statement does. This adds only what the dialect
does otherwise: integers of a fixed width, divisions of floats that never fail,
ranges that trap, and values that are copied where Python would share them.

It takes JSON on stdin, `[{"source": .., "name": .., "calls": [[arg, ..], ..]}]`,
and writes `[[{"ok": value} | {"trap": why} | {"error": why}, ..]]`.
"""

import ast
import json
import math
import operator
import struct
import sys
import traceback
import types
import typing


class Trap(Exception):
    """What ends the call in the dialect as well."""


def _int(name, bits, signed):
    lo = -(1 << bits - 1) if signed else 0
    hi = lo + (1 << bits) - 1

    class Int(int):
        def __new__(cls, x=0):
            if isinstance(x, float):
                x = 0 if math.isnan(x) else int(max(lo, min(x, hi)))
            return int.__new__(cls, (int(x) - lo) % (1 << bits) + lo)

    def operator(op):
        def method(self, other):
            if isinstance(other, Array):
                return NotImplemented
            if type(other) not in (int, Int):
                raise TypeError(f"{name} {op} {type(other).__name__}")
            return Int(getattr(int, op)(self, other))

        return method

    for op in ("add", "sub", "mul", "floordiv", "mod", "and", "or", "xor"):
        setattr(Int, f"__{op}__", operator(f"__{op}__"))
        setattr(Int, f"__r{op}__", operator(f"__r{op}__"))
    Int.__lshift__ = lambda self, by: Int(int(self) << int(by) % bits)
    Int.__rshift__ = lambda self, by: Int(int(self) >> int(by) % bits)
    Int.__pow__ = lambda self, by: Int(int(self) ** by)
    Int.__invert__ = lambda self: Int(~int(self))
    Int.__neg__ = lambda self: Int(-int(self))
    Int.__name__ = name
    return Int


class f32(float):
    def __new__(cls, x=0.0):
        try:
            x = struct.unpack("f", struct.pack("f", x))[0]
        except OverflowError:
            x = math.copysign(math.inf, x)
        return float.__new__(cls, x)

    def __neg__(self):
        return f32(-float(self))


for _op in ("add", "sub", "mul"):
    for _name in (f"__{_op}__", f"__r{_op}__"):
        # Two roundings, to 64 bits and then to 32, give what one would.
        setattr(f32, _name, lambda self, other, op=_name: f32(getattr(float, op)(self, float(other))))


INTS = {f"{'i' if signed else 'u'}{bits}": _int(f"{'i' if signed else 'u'}{bits}", bits, signed)
        for bits in (8, 16, 32, 64) for signed in (True, False)}
INTS["usize"] = usize = _int("usize", 32, False)


def divide(a, b):
    """`/`, which is for floats, and never fails."""
    kind = f32 if f32 in (type(a), type(b)) else float
    a, b = float(a), float(b)
    if b != 0:
        return kind(a / b)
    if a == 0 or math.isnan(a) or math.isnan(b):
        return kind(math.nan)
    return kind(math.copysign(math.inf, a) * math.copysign(1.0, b))


def floored(a, b, op):
    """`//` or `%`, which never fail on floats."""
    if isinstance(a, float) and b == 0:
        return divide(a, b) if op == "//" else type(a)(math.nan)
    return a // b if op == "//" else a % b


def sqrt(x):
    kind = f32 if type(x) is f32 else float
    return kind(math.sqrt(x)) if x >= 0 else kind(math.nan)


class Items(list):
    """What a `Slice` and a `FixedList` do alike."""

    def __getitem__(self, at):
        if isinstance(at, slice):
            start = 0 if at.start is None else at.start
            stop = len(self) if at.stop is None else at.stop
            if not 0 <= start <= stop <= len(self):
                raise Trap("a range is out of order or past the end")
            return Slice(list.__getitem__(self, slice(start, stop)))
        if not 0 <= at < len(self):
            raise Trap("an index is past the end")
        return list.__getitem__(self, at)


def put(items, at, value):
    if not isinstance(at, slice):
        items[at]
        return list.__setitem__(items, at, convert(items.item, value))
    if len(items[at]) != len(value):
        raise Trap("a slice keeps its length")
    list.__setitem__(items, at, [convert(items.item, x) for x in value])


class Slice(Items):
    __class_getitem__ = classmethod(types.GenericAlias)


class FixedList(Items):
    """Its type comes from where it is first put."""

    __class_getitem__ = classmethod(types.GenericAlias)
    item = room = None

    def __setitem__(self, at, value):
        put(self, at, value)

    def append(self, value):
        if len(self) == self.room:
            return False
        list.append(self, convert(self.item, value))
        return True

    def extend(self, values):
        if len(self) + len(values) > self.room:
            return False
        for value in list(values):
            list.append(self, clone(value))
        return True

    def remove_prefix(self, n):
        if not 0 <= n <= len(self):
            raise Trap("a prefix is longer than the list")
        del self[:n]


class Array(Items):
    """Its type comes from where it is first put, as a list's does."""

    __class_getitem__ = classmethod(types.GenericAlias)
    item = None
    is_copy = True

    def __setitem__(self, at, value):
        put(self, at, value)


def listed(*items):
    """`[a, b]`, which is a list of either kind until it is put somewhere."""
    return Literal(items)


class Literal(list):
    pass


def each(function):
    """Makes a function on numbers work on arrays as well."""

    def mapped(*args):
        arrays = [arg for arg in args if isinstance(arg, Array)]
        if not arrays:
            return function(*args)
        rows = [arg if isinstance(arg, Array) else [arg] * len(arrays[0]) for arg in args]
        result = Array(map(function, *rows))
        result.item = arrays[0].item
        return result

    return mapped


for _op in ("add", "sub", "mul"):
    setattr(Array, f"__{_op}__", each(getattr(operator, _op)))
    setattr(Array, f"__r{_op}__", each(lambda a, b, op=getattr(operator, _op): op(b, a)))
    setattr(Array, f"__i{_op}__", getattr(Array, f"__{_op}__"))
Array.__neg__ = each(operator.neg)


def pick(least, *args):
    """`min` or `max`, where a NaN wins, and -0 is below 0."""
    if any(x != x for x in args):
        return math.nan
    order = lambda x: (x, math.copysign(1.0, x) if isinstance(x, float) else 0)
    return min(args, key=order) if least else max(args, key=order)


def whole(function):
    """A function that rounds, which gives a float."""
    return lambda x: math.copysign(function(x), x) if math.isfinite(x) else x


class Mode:
    def __class_getitem__(cls, item):
        return types.GenericAlias(cls, item)


class Mut(Mode):
    pass


class Own(Mode):
    pass


class New(Mode):
    pass


def clone(value):
    """`copy(value)`."""
    if isinstance(value, FixedList):
        result = FixedList(clone(item) for item in value)
        result.item, result.room = value.item, value.room
        return result
    if isinstance(value, Array):
        result = Array(clone(item) for item in value)
        result.item = value.item
        return result
    if hasattr(value, "fields"):
        result = object.__new__(type(value))
        for name in value.fields:
            object.__setattr__(result, name, clone(getattr(value, name)))
        return result
    return value


def used(value):
    """What using a value gives: a copy if its type is `Copy`."""
    return clone(value) if getattr(value, "is_copy", False) else value


def convert(ty, value):
    """What `value` is as a `ty`."""
    while isinstance(ty, typing.TypeAliasType):
        ty = ty.__value__
    origin, args = typing.get_origin(ty), typing.get_args(ty)
    if origin in (types.UnionType, typing.Union):
        if value is None:
            return None
        members = [arg for arg in args if arg is not type(None)]
        if len(members) == 1:
            return convert(members[0], value)
        return used(value)
    if origin in (Mut, New):
        return value
    if origin is Own:
        return convert(args[0], value)
    if origin is Slice:
        return value if isinstance(value, Slice) else Slice(value)
    if isinstance(value, Literal):
        value, items = origin(), value
        value.item = args[0]
        list.extend(value, (convert(args[0], item) for item in items))
    if origin is FixedList:
        if value.room is None:
            value.item, value.room = args[0], typing.get_args(args[1])[0]
        return value
    if origin is Array:
        return clone(value)
    if ty in INTS.values():
        if type(value) is int:
            return ty(value)
        if type(value) is not ty:
            raise TypeError(f"a {type(value).__name__} where a {ty.__name__} goes")
        return value
    if ty in (float, f32) and type(value) in (int, float):
        return ty(value)
    return used(value)


def dataclass(cls):
    fields = dict(cls.__annotations__)
    cls.fields = cls.__match_args__ = tuple(fields)

    def init(self, *args, **named):
        given = dict(zip(fields, args)) | named
        for name in fields:
            setattr(self, name, given[name] if name in given else used(getattr(cls, name)))

    cls.__init__ = init
    cls.__setattr__ = lambda self, name, value: object.__setattr__(self, name, convert(fields[name], value))
    return cls


Copy = object()


def derive(*_):
    def mark(cls):
        cls.is_copy = True
        return cls

    return mark


class Rewrite(ast.NodeTransformer):
    """Puts in the conversions and copies that types ask for."""

    def __init__(self, tree):
        # For each function, which of its parameters are `mut`. Methods are
        # found by name, so no two may share one.
        self.heads = {node.name: self.changed(node) for node in ast.walk(tree)
                      if isinstance(node, ast.FunctionDef)}
        self.types = {}
        self.returns = None

    @staticmethod
    def changed(function):
        def is_mut(arg):
            note = arg.annotation
            return isinstance(note, ast.Subscript) and note.value.id == "mut"

        args = [arg for arg in function.args.args if arg.arg != "self"]
        return [arg.arg for arg in args], {arg.arg for arg in args if is_mut(arg)}

    @staticmethod
    def call(name, *args):
        return ast.Call(ast.Name(name, ast.Load()), list(args), [])

    def visit_ImportFrom(self, node):
        # `NAMES` has what these do, without CPython's errors.
        return None if node.module in ("dataclasses", "math") else node

    def visit_FunctionDef(self, node):
        outer = self.types, self.returns
        args = [arg for arg in node.args.args if arg.annotation and arg.arg != "self"]
        self.types = {arg.arg: arg.annotation for arg in args}
        self.returns = node.returns
        body = [self.assign(arg.arg, self.call("convert", arg.annotation, self.name(arg.arg))) for arg in args]
        node.body = body + self.block(node.body)
        self.types, self.returns = outer
        node.decorator_list = []
        return node

    @staticmethod
    def name(name):
        return ast.Name(name, ast.Load())

    @staticmethod
    def assign(name, value):
        return ast.Assign([ast.Name(name, ast.Store())], value)

    def block(self, stmts):
        result = []
        for stmt in stmts:
            new = self.visit(stmt)
            result += new if isinstance(new, list) else [new]
        return result

    def visit_AnnAssign(self, node):
        if not self.returns:
            return node
        if isinstance(node.value, ast.Call) and ast.unparse(node.value.func) == "borrow":
            return self.visit_Assign(ast.Assign([node.target], node.value))
        self.types[node.target.id] = node.annotation
        return self.assign(node.target.id, self.call("convert", node.annotation, self.visit(node.value)))

    def visit_Assign(self, node):
        [target] = node.targets
        if isinstance(node.value, ast.Call) and ast.unparse(node.value.func) == "borrow":
            # The thing itself, where a call would copy it.
            [arg] = node.value.args
            return ast.Assign(node.targets, self.visit(arg))
        value = self.visit(node.value)
        known = self.types.get(target.id) if isinstance(target, ast.Name) else None
        node.value = self.call("convert", known, value) if known else self.call("used", value)
        node.targets = [self.visit(target)]
        return node

    def visit_Return(self, node):
        if node.value:
            node.value = self.call("convert", self.returns, self.visit(node.value))
        return node

    def visit_List(self, node):
        return self.call("listed", *(self.call("used", self.visit(item)) for item in node.elts))

    def visit_BinOp(self, node):
        if isinstance(node.left, ast.List):
            [item] = node.left.elts
            return self.call("repeated", self.visit(item), node.right)
        self.generic_visit(node)
        if isinstance(node.op, ast.FloorDiv | ast.Mod):
            op = "//" if isinstance(node.op, ast.FloorDiv) else "%"
            return self.call("floored", node.left, node.right, ast.Constant(op))
        return self.call("divide", node.left, node.right) if isinstance(node.op, ast.Div) else node

    def visit_Call(self, node):
        name = node.func.id if isinstance(node.func, ast.Name) else node.func.attr
        params, changed = self.heads.get(name, ([], set()))
        node.func = self.visit(node.func)
        for i, arg in enumerate(node.args):
            arg = self.visit(arg)
            is_mut = i < len(params) and params[i] in changed
            node.args[i] = arg if is_mut else self.call("used", arg)
        for keyword in node.keywords:
            keyword.value = self.visit(keyword.value)
            if keyword.arg not in changed:
                keyword.value = self.call("used", keyword.value)
        return node

    def visit_match_case(self, node):
        names = [part.name for part in ast.walk(node.pattern) if getattr(part, "name", None)]
        node.guard = node.guard and self.visit(node.guard)
        copies = [self.assign(name, self.call("used", self.name(name))) for name in names]
        node.body = copies + self.block(node.body)
        return node


NAMES = INTS | {
    "f32": f32, "f64": float, "Slice": Slice, "FixedList": FixedList, "mut": Mut, "own": Own, "new": New,
    "Copy": Copy, "derive": derive, "dataclass": dataclass, "copy": clone, "used": used,
    "convert": convert, "divide": divide, "floored": floored, "sqrt": sqrt,
    "Array": Array, "listed": listed, "repeated": lambda item, times: Literal([item] * times),
    "abs": each(lambda x: type(x)(math.fabs(x) if isinstance(x, float) else abs(int(x)))),
    "min": each(lambda *args: pick(True, *args)),
    "max": each(lambda *args: pick(False, *args)),
    "clamp": each(lambda x, lo, hi: pick(True, pick(False, x, lo), hi)),
    "floor": whole(math.floor), "ceil": whole(math.ceil), "round": whole(round),
    "copysign": math.copysign,
    "len": lambda xs: usize(len(xs)),
    "range": lambda *ends: (usize(i) for i in range(*ends)),
}


def run(program):
    tree = ast.parse(program["source"])
    tree = ast.fix_missing_locations(Rewrite(tree).visit(tree))
    scope = {"__name__": "program", **NAMES}
    exec(compile(tree, "<program>", "exec"), scope)
    for args in program["calls"]:
        try:
            yield {"ok": scope[program["name"]](*args)}
        except (Trap, ZeroDivisionError) as why:
            yield {"trap": str(why)}
        except Exception:
            yield {"error": traceback.format_exc()}


if __name__ == "__main__":
    json.dump([list(run(program)) for program in json.load(sys.stdin)], sys.stdout)
