"""Built-in systems that any target can add.

`Publish` sends records to other targets, and `Subscribe` receives them. `Db`
is an embedded database, which is how a gateway records telemetry. `DlSlot`
and `ChannelRegistry` support channels.

These systems are built into the host rather than supplied by a pack, so
their pack has no library and is left out of the config's pack list.

`Publish` and `Subscribe` each take one `transport`: `Listen` on an
address, `Connect` to an address, or dial a `Peer` link in the same
deployment, which `metor build` turns into an address. `Target.add` makes
the transport a resource named ``{name}_ep``, with each `.` of the name as
`_`, and grants it to the link's `ep`. A `Db` only listens.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Literal, Sequence, TypeVar

from . import _generated
from ._cal import Calibrated
from ._config import ConfigError, duration
from ._fields import Field
from ._generated import IO_RECORDS, SequenceRegistry
from ._io import Kind, PeerDial, TcpDial, TcpListen
from ._model import (
    Item,
    OutPort,
    Record,
    Source,
    Sources,
    System,
    _edges,
    _item_ports,
    _json,
    _unique,
)
from ._target import SystemHandle, Target, _targets

P = TypeVar("P", bound=OutPort[Any])

MAX_CONNECTIONS = 8
CONN_CAP = 1 << 20


@dataclass(frozen=True)
class Listen:
    """Listen on ``addr`` and serve up to ``max_connections`` peers at once,
    taking peers from the ``allow`` CIDR blocks, or any peer when ``allow``
    is empty."""

    addr: str
    max_connections: int = MAX_CONNECTIONS
    allow: Sequence[str] = ()

    def _kind(self) -> Kind:
        return TcpListen(self.addr, tuple(self.allow))


@dataclass(frozen=True)
class Connect:
    """Dial ``addr``, a ``host:port``, and keep one connection open. Hostnames
    are resolved when the coordinator is built."""

    addr: str

    def _kind(self) -> Kind:
        return TcpDial(_check_addr(self.addr))


@dataclass(frozen=True)
class Peer:
    """Dial ``link``, a link on another target in the same deployment."""

    link: Link | Db | SystemHandle

    def __post_init__(self) -> None:
        if not isinstance(self.link, SystemHandle):
            raise ConfigError(f"`Peer` takes a link's handle, got {self.link!r}")

    def _kind(self) -> Kind:
        assert isinstance(self.link, SystemHandle)
        return PeerDial(_namespace(self.link), self.link._name)


Transport = Listen | Connect | Peer
"""How a link gets its connections."""


def _check_addr(addr: str) -> str:
    """Returns ``addr`` if it is a ``host:port`` address."""
    host, sep, port = addr.rpartition(":")
    if not sep or not host or not port.isdigit():
        raise ConfigError(f"`{addr}` is not a `host:port` address")
    bracketed = host.startswith("[") and host.endswith("]")
    if ":" in host and not bracketed:
        raise ConfigError(f"`{addr}` names an IPv6 host without brackets, as `[::1]:2240`")
    return addr


class Link(System):
    """Base class for systems that send or receive records over a network
    connection.

    Peers identify a link by its target's namespace and its own name.
    """

    _caps = ("ep",)

    def __init__(
        self,
        params: dict[str, Any],
        transport: Transport,
        items: Sequence[Item] = (),
        records: Sequence[type[Record]] = (),
    ) -> None:
        if not isinstance(transport, (Listen, Connect, Peer)):
            raise ConfigError(
                f"a link's transport is a `Listen`, `Connect`, or `Peer`, got {transport!r}"
            )
        self._transport = transport
        super().__init__({}, params, items=items, records=records)

    @property
    def _peer(self) -> SystemHandle | None:
        if isinstance(self._transport, Peer):
            assert isinstance(self._transport.link, SystemHandle)
            return self._transport.link
        return None

    def _bind(self, target: Target, name: str) -> None:
        target.resource(_endpoint(name), self._transport._kind())

    def _grants_for(self, target: Target, index: int) -> dict[str, Any]:
        return {"ep": target._resources[_endpoint(target._entry(index).name)]}

    def _params_for(self, target: Any, index: int) -> Any:
        params = {
            "namespace": target.namespace,
            "link": target._entry(index).name,
            **self._params,
        }
        if isinstance(self._transport, Listen):
            params["max_connections"] = self._transport.max_connections
        else:
            params["dialing"] = True
        return params


def _endpoint(link: str) -> str:
    """The name of the resource link ``link`` is granted as its `ep`."""
    return f"{link.replace('.', '_')}_ep"


class _Sink(System):
    """A system that reads the ports listed in `items`.

    With `all`, it also reads every port of every system added before it.
    """

    _items: list[Item] = []
    _all: bool = False

    def _sink(self, items: Sequence[Item], all: bool) -> None:
        self._items = list(items)
        self._all = all

    def _inputs_for(self, target: Target, index: int) -> dict[str, list[Source[Any]]]:
        if not self._all:
            return self._inputs
        earlier = [target._handles[entry.name] for entry in target._systems[:index]]
        ports = [p for p in _item_ports(earlier) if p.record is None or p.record._name not in IO_RECORDS]
        return _edges(_item_ports(self._items) + ports)


class Publish(_Sink, Link, _generated.Publish):
    """Sends records to every connected peer.

    `items` lists what to publish. An item is either a system handle, which
    publishes all of that system's ports, or a single port. With `all`, it
    publishes every system added before this one.

    ``conn_cap`` sizes each connection's buffers and the batch. It must
    be at least the largest record published plus 16 bytes, so an image link
    needs one above its image's size; the build checks it.
    """

    def __init__(
        self,
        items: Sequence[Item] = (),
        *,
        transport: Transport,
        conn_cap: int = CONN_CAP,
        all: bool = False,
    ) -> None:
        super().__init__({"conn_cap": conn_cap}, transport, items=items)
        self._sink(items, all)


class Db(_Sink, _generated.Db):
    """An embedded database that records telemetry.

    It stores every record from the ports in `items`, and serves the database
    to clients on `listen`. `path` is the database directory. When unset, a
    fresh temporary directory is used. `keep` says whether the database
    survives the run stopping; by default a temporary database is deleted
    and one at a `path` is kept. With `all`, it records every system added
    before this one.

    Its commands are the records of every `Subscribe` whose `peer` is this
    db. A frame is a command for the one subscriber port that takes it. They
    are collected when the config is emitted.
    """

    def __init__(
        self,
        listen: str,
        path: str | None = None,
        items: Sequence[Item] = (),
        all: bool = False,
        keep: bool | None = None,
    ) -> None:
        super().__init__({}, {}, items=items)
        self._sink(items, all)
        self._listen = listen
        self._path = path
        self._keep = keep

    def _params_for(self, target: Any, index: int) -> Any:
        params = {
            "listen": self._listen,
            "path": self._path,
            "namespace": target.namespace,
            "commands": self._commands(),
        }
        if self._keep is not None:
            params["on_exit"] = "keep" if self._keep else "delete"
        return params

    def _commands(self) -> list[Any]:
        """Returns the commands that subscribers of this db take: each message
        record by name, then each frame record with the path of the
        subscriber port it is laid out for."""
        names: set[str] = set()
        frames: list[dict[str, str]] = []
        for target in _targets:
            for entry in target._systems:
                system = entry.system
                if not isinstance(system, Subscribe) or system._peer is None:
                    continue
                if system._peer._system is not self:
                    continue
                records = [copy.record for copy in system._peer_copies()] + system._records
                names.update(record._name for record in records if record._kind == "msg")
                for record in system._records:
                    if record._kind == "frame":
                        port = _port_path(target.namespace, entry.name, record._name)
                        frames.append({"frame": record._name, "port": port})
        return [*sorted(names), *sorted(frames, key=lambda frame: frame["port"])]


def _port_path(namespace: str | None, system: str, port: str) -> str:
    """The ``{namespace}.{system}.{port}`` path a port's components are named
    under, leaving out an empty namespace."""
    return ".".join(part for part in (namespace, system, port) if part)


class Subscribe(Link, _generated.Subscribe):
    """Receives records from peers and writes them to its own output ports.

    `records` lists message classes to accept. Each one gets an output port
    named after the record.

    With a `Peer` transport, the subscriber copies ports that the peer
    `Publish` serves. `items` lists which of the peer's ports to copy, and each copy
    keeps its `{system}.{port}` name. A message record gets only one port,
    even if the peer publishes it on several; the first one listed wins.
    With neither `items` nor `records`, it copies everything the peer
    publishes. Use `port()` to get this subscriber's copy of a peer's port.

    ``conn_cap`` sizes each connection's buffers. It must be at least
    the largest record received plus 16 bytes, so an image link needs one
    above its image's size; the build checks it.
    """

    def __init__(
        self,
        records: Sequence[type[Record]] = (),
        *,
        transport: Transport,
        items: Sequence[Item] = (),
        conn_cap: int = CONN_CAP,
    ) -> None:
        if items and not isinstance(transport, Peer):
            raise ConfigError("`items` names a peer's ports, so it needs a `Peer` transport")
        super().__init__({"conn_cap": conn_cap}, transport, records=records)
        self._items = list(items)
        self._records = list(records)
        self._copies: list[Copy] | None = None

    def _port_map(self) -> dict[str, type[Record]]:
        return {**{copy.port: copy.record for copy in self._peer_copies()}, **self._ports}

    def _outputs_for(self, target: Any, index: int) -> list[dict[str, Any]]:
        if self._peer is None:
            return self._dyn_outputs
        peer = {"target": _namespace(self._peer), "link": self._peer._name}
        copies = [
            {"port": copy.port, "peer": {**peer, "port": copy.source}}
            for copy in self._peer_copies()
        ]
        return copies + self._dyn_outputs

    def port(self, source: P) -> P:
        """Returns this subscriber's copy of ``source``, a port of its peer's
        target."""
        return self._port(source, self._name, self._target)

    def _port(self, source: P, name: str, target: Any) -> P:
        for copy in self._peer_copies():
            if copy.target is not source.target:
                continue
            same_port = copy.source == source.name
            same_msg = (
                source.kind == "msg"
                and source.record is not None
                and copy.record._name == source.record._name
            )
            if same_port or same_msg:
                return type(source)(name, copy.port, copy.record, target)
        raise ConfigError(f"`{name}` does not copy `{source.name}`")

    def _peer_copies(self) -> list[Copy]:
        """Returns one copy for each of the peer's ports this subscriber
        takes."""
        if self._copies is None:
            self._copies = _copies(self._peer, self._items, self._records) if self._peer else []
        return self._copies


@dataclass(frozen=True)
class Copy:
    """An output port that copies one of a peer's published ports.

    ``port`` is the name on this subscriber, ``record`` is its record class,
    and ``source`` is the name of the peer's port it copies.
    """

    port: str
    record: type[Record]
    source: str
    target: Any


def _copies(peer: SystemHandle, items: Sequence[Item], records: Sequence[type[Record]]) -> list[Copy]:
    published = _published(peer)
    if items:
        wanted = _item_ports(items)
    elif records:
        wanted = []
    else:
        wanted = published
    copies: list[Copy] = []
    for port in wanted:
        record = port.record
        if record is None:
            raise ConfigError(f"`{port.name}` carries no record class")
        taken = any(
            copy.port == port.name or (record._kind == "msg" and copy.record._name == record._name)
            for copy in copies
        )
        if not taken:
            copies.append(Copy(port.name, record, port.name, port.target))
    return copies


def _published(peer: SystemHandle) -> list[OutPort[Any]]:
    """Returns every port the peer link publishes, including those added by
    `all`."""
    system = peer._system
    if not isinstance(system, Publish):
        return []
    inputs = system._inputs_for(peer._target, peer._target.index(peer._name))
    return [sources[0] for sources in inputs.values() if isinstance(sources[0], OutPort)]


def _namespace(peer: Link | Db | SystemHandle) -> str:
    if not isinstance(peer, SystemHandle):
        raise ConfigError(f"expected a system handle, got {peer!r}")
    namespace = peer._target.namespace
    if not namespace:
        raise ConfigError(f"the target of peer `{peer._name}` names no namespace")
    return namespace


class DlSlot(_generated.DlSlot):
    """A slot in the schedule that can swap which pack system runs in it.

    A `Load` command on the slot's channel picks the system to run.
    ``allow`` lists the pack systems it can load; each is named by its type,
    and all must have the same ports as the first. ``initial`` names the
    system loaded at boot. Inputs are wired on the slot itself, using the
    first system's input names as keywords. The slot must be added with
    ``channel=`` on `Target.add`.
    """

    def __init__(
        self, allow: Sequence[System], initial: str | None = None, **inputs: Sources[Any]
    ) -> None:
        if not allow:
            raise ConfigError("a slot allows at least one system")
        for system in allow:
            _check_candidate(system)
        names = _unique([system._ty for system in allow], "a slot allows")
        if initial is not None and initial not in names:
            raise ConfigError(f"`initial` names `{initial}`, which `allow` does not list")
        candidates = [_candidate(system) for system in allow]
        super().__init__(inputs, {"allow": candidates, "initial": initial})
        self._allow = list(allow)
        self._initial = initial
        self._ports = dict(type(allow[0])._ports)
        self._names = names

    def _params_for(self, target: Any, index: int) -> Any:
        candidates = [_candidate(system, target) for system in self._allow]
        return {"allow": candidates, "initial": self._initial}


def _check_candidate(system: Any) -> None:
    if not isinstance(system, System) or not system._pack.lib:
        raise ConfigError(f"a slot allows pack systems, got {system!r}")
    if any(system._inputs.values()):
        raise ConfigError(f"`{system._ty}` in a slot takes its inputs on the slot")


def _candidate(system: System, target: Target | None = None) -> dict[str, Any]:
    """Returns one `allow` entry: the system's type and params, and the pack
    that `metor build` opens to resolve it."""
    _check_candidate(system)
    pack = system._pack.to_json()
    if target is not None:
        pack = {**pack, **target._wasm.get(system._pack.id, {})}
    return {
        "name": system._ty,
        "ty": system._ty,
        "params": _json(system._params) or None,
        "pack": pack,
    }


_CHANNEL_STATUS_FIELDS = (
    "state",
    "loaded",
    "artifact",
    "hash",
    "accepts",
    "elapsed",
    "abort_elapsed",
)
"""The fields of a channel's ``channel_status``, each its own component."""


def _channel_spec(name: str, id: str, system: System, namespace: str | None) -> dict[str, Any]:
    """Returns one registry entry: the channel, what it can load, the wrapped
    system's type, and the full component name of each field of its
    ``channel_status``, plus ``message``, the text of its ``channel_message``."""
    prefix = ".".join(part for part in (namespace, id) if part)
    components = {field: f"{prefix}.channel_status.{field}" for field in _CHANNEL_STATUS_FIELDS}
    components["message"] = f"{prefix}.channel_message.text"
    return {
        "name": name,
        "available": system._names if isinstance(system, DlSlot) else [],
        "system": system._ty,
        "components": components,
    }


class ChannelRegistry(_generated.ChannelRegistry):
    """Publishes a list of the target's channels.

    The list includes the candidates each slot can load and names the
    components carrying each channel's state. It is written on the first
    cycle and then once a second.
    """

    def __init__(self) -> None:
        super().__init__({}, {})

    def _params_for(self, target: Any, index: int) -> Any:
        channels = [
            _channel_spec(name, id, system, target.namespace)
            for name, id, system in target._channels()
        ]
        return {"channels": channels, "period": max(1, round(target.cycle_rate))}

    registry: OutPort[SequenceRegistry]


TRIGGERS = ("any", "all", "cycle")
"""The `on=` rules that name no port."""


class Mux(_generated.Mux):
    """Builds new frames from fields of existing frames.

    Each keyword names an output port and gives a record instance whose
    fields map to port fields, as ``Body(q=nav.est.q)``. ``on`` is the
    input whose records trigger an emit, or ``"any"``, ``"all"``, or
    ``"cycle"``; a mux with one input defaults to it. ``timestamp`` is the
    input whose latest stamp stamps each output, or ``"now"`` for the cycle
    time. ``max_age`` withholds an output while any input it maps is older
    than that many seconds, by this target's clock.
    """

    def __init__(
        self,
        *,
        on: OutPort[Any] | Literal["any", "all", "cycle"] | None = None,
        timestamp: OutPort[Any] | Literal["now"] | None = None,
        max_age: float | None = None,
        **outputs: Record,
    ) -> None:
        for key, record in outputs.items():
            if not isinstance(record, Record) or record._kind != "frame":
                raise ConfigError(f"mux output `{key}` takes a frame record instance, got {record!r}")
        ports = _mux_inputs(outputs, on, timestamp)
        common = {"on": _trigger(on, ports), "stamp": _stamp(timestamp, on, ports)}
        if max_age is not None:
            common["max_age"] = _duration(max_age)
        params = {
            "inputs": [p.name for p in ports],
            "outputs": [{"port": k, **common, "fields": _fields(r)} for k, r in outputs.items()],
        }
        dyn = [{"port": key, "record": record._name} for key, record in outputs.items()]
        super().__init__({}, params, outputs=dyn, items=ports)
        self._ports = {**{k: type(r) for k, r in outputs.items()}, **type(self)._ports}
        records = [p.record for p in ports] + [type(r) for r in outputs.values()]
        self._record_packs = tuple(r._pack for r in records if r is not None and r._pack is not None)
        self._mux_inputs = ports

    def _bind(self, target: Target, name: str) -> None:
        for port in self._mux_inputs:
            if port.target is not None and port.target is not target:
                raise ConfigError(f"mux `{name}` reads `{port.name}`, a port on another target")

    if TYPE_CHECKING:

        def __getattr__(self, port: str) -> Any: ...


def _mux_inputs(outputs: dict[str, Record], on: Any, timestamp: Any) -> list[OutPort[Any]]:
    """The distinct frame ports the mappings, ``on``, and ``timestamp`` read, in order."""
    ports: list[OutPort[Any]] = []
    sources = [_source(f).port for r in outputs.values() for f in r._mapping.values()]
    for port in sources + [on, timestamp]:
        if isinstance(port, OutPort) and all(
            port.name != p.name or port.target is not p.target for p in ports
        ):
            if port.record is None or port.record._kind != "frame":
                raise ConfigError(f"a mux reads frames; `{port.name}` carries a message")
            ports.append(port)
    return ports


def _trigger(on: Any, ports: list[OutPort[Any]]) -> Any:
    if on is None:
        if len(ports) != 1:
            raise ConfigError(f"a mux reading {len(ports)} ports needs `on=`")
        return {"input": ports[0].name}
    if isinstance(on, OutPort):
        return {"input": on.name}
    if on not in TRIGGERS:
        raise ConfigError(f"`on=` takes a port or one of {TRIGGERS}, got {on!r}")
    return on


def _stamp(timestamp: Any, on: Any, ports: list[OutPort[Any]]) -> Any:
    """Returns the timestamp source: ``timestamp`` if given, otherwise the trigger
    port, or ``"now"`` for the cycle timestamp."""
    if isinstance(timestamp, OutPort):
        return {"input": timestamp.name}
    if timestamp not in (None, "now"):
        raise ConfigError(f"`timestamp=` takes a port or \"now\", got {timestamp!r}")
    if timestamp is None and on not in TRIGGERS:
        return _trigger(on, ports)
    return "now"


def _duration(seconds: float) -> dict[str, int]:
    return duration(seconds, "`max_age=`")


def _source(value: Field[Any] | Calibrated) -> Field[Any]:
    return value.source if isinstance(value, Calibrated) else value


def _fields(record: Record) -> list[dict[str, Any]]:
    return [_field(dst, value) for dst, value in record._mapping.items()]


def _field(dst: str, value: Field[Any] | Calibrated) -> dict[str, Any]:
    """One mapping; a `Calibrated` one carries ``cal``."""
    source = _source(value)
    out: dict[str, Any] = {"dst": dst, "input": source.port.name, "src": source.path}
    if isinstance(value, Calibrated):
        out["cal"] = value.cal.to_json()
    return out
