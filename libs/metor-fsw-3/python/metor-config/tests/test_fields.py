"""Tests for port fields and record mappings."""

from __future__ import annotations

import unittest
from typing import Any

from adcs_stub import Est, ModeCmd, MotorCmd, Nav, Plant

from metor_config import ArrayField, ConfigError, Field, Target


def array(field: Field[Any]) -> ArrayField[Any, Any]:
    if not isinstance(field, ArrayField):
        raise TypeError(f"{field!r} is not an ArrayField")
    return field


class FieldsTest(unittest.TestCase):
    def setUp(self) -> None:
        target = Target(10.0)
        self.plant = target.add("plant", Plant())
        self.nav = target.add("nav", Nav(imu=self.plant.imu))

    def test_leaf_maps(self) -> None:
        gyro = self.plant.imu.field("gyro")
        MotorCmd(torque=gyro)
        self.assertEqual((gyro.path, gyro.signature), ("gyro", "f64[3]"))

    def test_message_record(self) -> None:
        with self.assertRaisesRegex(ConfigError, "message"):
            ModeCmd()
        with self.assertRaisesRegex(ConfigError, "message"):
            self.plant.log.field("text")

    def test_non_field_value(self) -> None:
        with self.assertRaisesRegex(ConfigError, "takes a port field"):
            Est(q=self.plant.imu)  # pyright: ignore[reportArgumentType]


class ElementsTest(unittest.TestCase):
    def setUp(self) -> None:
        target = Target(10.0)
        self.plant = target.add("plant", Plant())
        self.nav = target.add("nav", Nav(imu=self.plant.imu))
        self.gyro = array(self.plant.imu.field("gyro"))
        self.p = array(self.nav.est.field("p"))

    def test_element_of_a_shaped_leaf(self) -> None:
        element = self.gyro[1]
        self.assertEqual(element.path, "gyro.1")
        by_path = self.plant.imu.field("gyro.1")
        self.assertEqual(by_path.path, "gyro.1")

    def test_element_maps_from_a_scalar(self) -> None:
        cmd = MotorCmd(**{"torque.0": self.nav.est.field("bias.a")})
        self.assertEqual(list(cmd._mapping), ["torque.0"])

    def test_mapping_expands_to_paths(self) -> None:
        cmd = MotorCmd(torque={0: self.gyro[2], 1: self.gyro[0]})
        self.assertEqual(list(cmd._mapping), ["torque.0", "torque.1"])
        self.assertEqual(cmd._mapping["torque.0"].path, "gyro.2")

    def test_last_index(self) -> None:
        self.assertEqual(array(self.plant.imu.field("css"))[5].path, "css.5")
        MotorCmd(torque={2: self.gyro[2]})

    def test_two_dimensional(self) -> None:
        element = self.p[1][2]
        self.assertEqual(element.path, "p.1.2")
        Est(**{"bias.a": element})

    def test_split_array(self) -> None:
        gains = array(self.nav.est.field("gains"))
        self.assertEqual(gains[1].path, "gains.1")
        Est(gains={0: self.gyro[0]}, **{"gains.1": gains[0]})

    def test_field_is_not_iterable(self) -> None:
        with self.assertRaises(TypeError):
            list(self.gyro)  # pyright: ignore[reportArgumentType]


if __name__ == "__main__":
    unittest.main()
