import runpy
import unittest
from pathlib import Path


network = runpy.run_path(Path(__file__).resolve().parents[1] / 'scripts/seal-x86-wifi.py')['network']


class WirelessConfig(unittest.TestCase):
    def test_wpa_passphrase_vector(self):
        config = network(b'IEEE', b'password')
        self.assertIn(b'psk=f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e\n', config)
        self.assertNotIn(b'password', config)

    def test_binary_ssid_and_already_derived_psk(self):
        ssid = b'"\n}\nnetwork={\xff'
        key = b'AB' * 32
        config = network(ssid, key)
        self.assertIn(b'ssid=' + ssid.hex().encode() + b'\n', config)
        self.assertIn(b'psk=' + key + b'\n', config)
        self.assertEqual(config.count(b'network={'), 1)

    def test_invalid_lengths_and_nonhex_keys(self):
        for ssid, password in [(b'', b'password'), (b'a' * 33, b'password'),
                               (b'x', b'short'), (b'x', b'Z' * 64), (b'x', b'1' * 65)]:
            with self.assertRaises(ValueError):
                network(ssid, password)
