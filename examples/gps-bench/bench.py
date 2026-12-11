"""Sends a u-blox receiver the GPS signals of a site, over a cable, and checks
the fixes it makes of them.

The RF is off until `rf_arm` is started on the `gps` channel, from a panel on
2250. See the README before connecting anything."""

import os

from gps_bench_pack import Check, Site
from gps_sim_pack import GpsSim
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
from radio_pack import Radio, RadioState, RfArm
from ublox_pack import Ublox

# `METOR_GPS_BENCH_PORTS=pub,db` moves the two ports.
p_pub, p_db = os.environ.get("METOR_GPS_BENCH_PORTS", "2240,2250").split(",")
port = os.environ.get("METOR_GPS_BENCH_RECEIVER", "/dev/ttyACM0")

# The attenuators fitted between the B200 and the receiver.
ATTENUATION_DB = 30.0
# GPS L1 (Hz).
L1_HZ = 1575.42e6
# The level of `gps_sim`'s signal against full scale (dBFS), which the radio
# holds it to.
GPS_SIGNAL_DBFS = -21.3

# Where to keep the recording, which is otherwise deleted at the end.
recording = os.environ.get("METOR_GPS_BENCH_DB")

bench = Target(cycle_rate=100.0, namespace="bench")

site = bench.add("site", Site(latitude_deg=35.0844, longitude_deg=-106.6504, height=1600.0))
arm = bench.add("arm", RfArm(), channel="gps", start="stopped")
# The simulator reads the radio's state a cycle late.
radio_state = bench.loop(RadioState)
sim = bench.add(
    "sim",
    GpsSim(truth=site.truth, radio_state=radio_state, start="2026-12-10T12:00:00 GPST"),
)
radio = bench.add(
    "radio",
    Radio(
        blocks=sim.blocks,
        rf_enable=arm.rf_enable,
        frequency_hz=L1_HZ,
        attenuation_db=ATTENUATION_DB,
        signal_dbfs=GPS_SIGNAL_DBFS,
    ),
)
radio_state.connect(radio.state)
uart = bench.resource("receiver", Tty(port, baud=115_200))
receiver = bench.add("receiver", Ublox(uart=uart, cold_start=True, gps_only=True))
check = bench.add(
    "check",
    Check(
        truth=site.truth,
        radio_state=radio.state,
        sim_sky=sim.sky,
        gnss_fix=receiver.gnss_fix,
        gnss_sky=receiver.gnss_sky,
    ),
)
channels = bench.add("channels", ChannelRegistry())

# Everything but the samples, which would be 58 GB an hour.
published = [site, arm, sim.sim_status, sim.sky, sim.alarm_raised, sim.alarm_cleared, sim.log]
published += [sim.status, radio, receiver, check, channels]
# The db serves the whole network, and anyone who reaches it can turn the RF on.
pub = bench.add("pub", Publish(published, transport=Listen(f"127.0.0.1:{p_pub}")))
ground = Target(cycle_rate=100.0, namespace="ground")
db = ground.add("rec", gateway(peers=[pub], listen=f"0.0.0.0:{p_db}", path=recording)).db
commands = bench.add("cmds", Subscribe([SequenceCommand], transport=Peer(db)))
bench.commands(commands.sequence_command)

Deployment(targets=[bench, ground])
