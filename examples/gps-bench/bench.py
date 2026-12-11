"""Sends a u-blox receiver the GPS signals of a site, over a cable, and checks
the fixes it makes of them.

The RF is off until `gps_arm` is started on the `gps` channel, from a panel on
2250. See the README before connecting anything."""

import os

from gps_bench_pack import Check, Site
from gps_sim_pack import GpsArm, GpsSim
from metor_config import (
    ChannelRegistry,
    Deployment,
    Listen,
    Peer,
    Publish,
    SequenceCommand,
    Subscribe,
    Target,
    Tty,
    gateway,
)
from ublox_pack import Ublox

# `METOR_GPS_BENCH_PORTS=pub,db` moves the two ports.
p_pub, p_db = os.environ.get("METOR_GPS_BENCH_PORTS", "2240,2250").split(",")
port = os.environ.get("METOR_GPS_BENCH_RECEIVER", "/dev/ttyACM0")

# The attenuators fitted between the B200 and the receiver.
ATTENUATION_DB = 30.0

# Where to keep the recording, which is otherwise deleted at the end.
recording = os.environ.get("METOR_GPS_BENCH_DB")

bench = Target(cycle_rate=100.0, namespace="bench")

site = bench.add("site", Site(latitude_deg=35.0844, longitude_deg=-106.6504, height=1600.0))
arm = bench.add("arm", GpsArm(), channel="gps", start="stopped")
sim = bench.add(
    "sim",
    GpsSim(
        truth=site.truth,
        rf_enable=arm.rf_enable,
        start="2026-12-10T12:00:00 GPST",
        attenuation_db=ATTENUATION_DB,
    ),
)
uart = bench.resource("receiver", Tty(port, baud=115_200))
receiver = bench.add("receiver", Ublox(uart=uart, cold_start=True, gps_only=True))
bench.add(
    "check",
    Check(
        truth=site.truth,
        sim_status=sim.sim_status,
        sim_sky=sim.sky,
        gnss_fix=receiver.gnss_fix,
        gnss_sky=receiver.gnss_sky,
    ),
)
bench.add("channels", ChannelRegistry())

# The db serves the whole network, and anyone who reaches it can turn the RF on.
pub = bench.add("pub", Publish(transport=Listen(f"127.0.0.1:{p_pub}"), all=True))
ground = Target(cycle_rate=100.0, namespace="ground")
db = ground.add("rec", gateway(peers=[pub], listen=f"0.0.0.0:{p_db}", path=recording)).db
commands = bench.add("cmds", Subscribe([SequenceCommand], transport=Peer(db)))
bench.commands(commands.sequence_command)

Deployment(targets=[bench, ground])
