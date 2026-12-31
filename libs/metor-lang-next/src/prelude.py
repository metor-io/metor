"""What every module can use without an import. A module's own names come first.

A name that begins with `_` is only for the compiler, which also makes the body
of each `@intrinsic`. What begins with `unsafe_` relies on the caller for what its
docstring says, and nothing checks that.
"""


class Seq[T](Protocol):
    """What `len(xs)`, `xs[i]`, and `for x in xs` work on."""

    def __len__(self) -> u32: ...
    def __getitem__(self, i: u32, /) -> ref[T]: ...


class SeqMut[T](Seq[T], Protocol):
    """One whose elements can be changed, as in `xs[i] = x`."""

    def __getitem_mut__(self: mut[Self], i: u32, /) -> mut[T]: ...


class Sliced[T](Seq[T], Protocol):
    """One that `xs[a:b]` works on, as its elements are next to each other."""

    def __slice__(self, start: u32, end: u32, /) -> Slice[T]: ...


class SlicedMut[T](Sliced[T], SeqMut[T], Protocol):
    """One that `xs[a:b] = ys` works on."""

    def __set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[T], /) -> None: ...


class Index[K, T](Protocol):
    """What has a `T` for each key, as in `xs[key]`."""

    def __getitem__(self, key: ref[K], /) -> ref[T]: ...


class IndexMut[K, T](Index[K, T], Protocol):
    """One that can be changed, as in `xs[key] = x`."""

    def __getitem_mut__(self: mut[Self], key: ref[K], /) -> mut[T]: ...


class Slice[T](Sliced[T]):
    """A read-only view of `T`s that are next to each other."""

    @intrinsic
    def __len__(self) -> u32: ...
    @intrinsic
    def __getitem__(self, i: u32) -> ref[T]: ...
    @intrinsic
    def __slice__(self, start: u32, end: u32) -> Slice[T]: ...


class Array[T, N: u32](SlicedMut[T]):
    """`N` values of type `T`."""

    @intrinsic
    def __len__(self) -> u32: ...
    @intrinsic
    def __getitem__(self, i: u32) -> ref[T]: ...
    @intrinsic
    def __getitem_mut__(self: mut[Self], i: u32) -> mut[T]: ...
    @intrinsic
    def __slice__(self, start: u32, end: u32) -> Slice[T]: ...
    @intrinsic
    def __set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[T]) -> None: ...


@intrinsic
def _transmute[A, B](x: A, /) -> B:
    """The bytes of `x` as a `B`, which has as many. Neither can be a scalar.

    If the result borrows something, nothing knows what. So the function around this
    has to have a signature that says it."""
    ...


def min[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](a: T, b: T, /) -> T:
    """The lower of two numbers. It is NaN if either is."""
    # Only a NaN differs from itself.
    return a if a < b or a != a else b


def max[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](a: T, b: T, /) -> T:
    """The higher of two numbers. It is NaN if either is."""
    return a if a > b or a != a else b


def find[T: Eq](xs: Slice[T], x: ref[T], /) -> u32 | None:
    """Where the first element is that equals `x`."""
    for i, other in enumerate(xs):
        if other == x:
            return i
    return None


@intrinsic
def _move_items[T, N: u32](xs: mut[Array[T, N]], start: u32, to: u32, count: u32, /) -> None:
    """Copies as many elements from `start` on to `to` on. Nothing checks that they are there."""
    ...


def shift_left[T: Copy, N: u32](xs: mut[Array[T, N]], x: T, /) -> T:
    """Moves each element down by one, puts `x` last, and returns what was first."""
    first = copy(xs[0])
    _move_items(xs, 1, 0, N - 1)
    xs[N - 1] = x
    return first


def shift_right[T: Copy, N: u32](xs: mut[Array[T, N]], x: T, /) -> T:
    """Moves each element up by one, puts `x` first, and returns what was last."""
    last = copy(xs[N - 1])
    _move_items(xs, 0, 1, N - 1)
    xs[0] = x
    return last


def _same_slices[T: Eq](a: Slice[T], b: Slice[T], /) -> bool:
    """`a == b`"""
    if len(a) != len(b):
        return False
    for i, x in enumerate(a):
        if x != b[i]:
            return False
    return True


def _same_arrays[T: Eq, N: u32](a: ref[Array[T, N]], b: ref[Array[T, N]], /) -> bool:
    """`a == b`, for arrays that are long. The compiler compares short ones in place."""
    return _same_slices(a, b)


@derive(Copy)
class MaybeUninit[T]:
    """Room for a `T`, which may not be there yet."""

    _value: T

    @intrinsic
    def __init__(self) -> None:
        """Leaves it unset, which takes no time."""
        ...

    def write(self: mut[Self], x: T, /) -> None:
        """Sets it to `x`."""
        self._value = x

    def unsafe_get(self: mut[Self]) -> mut[T]:
        """Borrows the value. It has to be set."""
        return self._value

    @intrinsic
    def unsafe_take(self: mut[Self]) -> T:
        """Moves the value out. It has to be set, and is not after this."""
        ...


@intrinsic
def uninit_array[T, N: u32]() -> Array[MaybeUninit[T], N]:
    """Makes an array of which nothing is set, which takes no time."""
    ...


def unsafe_assume_init[T](xs: Slice[MaybeUninit[T]], /) -> Slice[T]:
    """Views the values in `xs`. All of them have to be set."""
    return _transmute(xs)


class FixedList[T, N: u32](SlicedMut[T]):
    """A list with room for `N` elements, which are in the list itself."""

    _items: Array[MaybeUninit[T], N]
    # As many of the first items are set.
    _len: u32

    def __init__(self) -> None:
        self._items = uninit_array()
        self._len = 0

    def append(self: mut[Self], x: T, /) -> bool:
        """Adds `x` at the end. If the list is full, this drops `x` and returns `False`."""
        if self._len == N:
            return False
        self._items[self._len].write(x)
        self._len += 1
        return True

    def pop(self: mut[Self]) -> T | None:
        """Removes the last element."""
        if self._len == 0:
            return None
        self._len -= 1
        return self._items[self._len].unsafe_take()

    def shift_left(self: mut[Self], x: T, /) -> T:
        """Moves each element down by one, puts `x` last, and returns what was first.

        An empty list has no room for `x`, so this returns that."""
        if self._len == 0:
            return x
        first = self._items[0].unsafe_take()
        _move_items(self._items, 1, 0, self._len - 1)
        self._items[self._len - 1].write(x)
        return first

    def shift_right(self: mut[Self], x: T, /) -> T:
        """Moves each element up by one, puts `x` first, and returns what was last.

        An empty list has no room for `x`, so this returns that."""
        if self._len == 0:
            return x
        last = self._items[self._len - 1].unsafe_take()
        _move_items(self._items, 0, 1, self._len - 1)
        self._items[0].write(x)
        return last

    def __len__(self) -> u32:
        return self._len

    def __getitem__(self, i: u32) -> ref[T]:
        return self[:][i]

    def __getitem_mut__(self: mut[Self], i: u32) -> mut[T]:
        # `N` is outside the array.
        return self._items[i if i < self._len else N].unsafe_get()

    def __slice__(self, start: u32, end: u32) -> Slice[T]:
        items: Slice[T] = _transmute(self._items[:self._len])
        return items[start:end]

    def __set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[T]) -> None:
        # What calls this checked that a `T` is `Copy`.
        # `N + 1` is outside the array.
        self._items[start:end if end <= self._len else N + 1] = _transmute(values)
