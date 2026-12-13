#!/usr/bin/env python3
"""Run under sops exec-env. Only age ciphertext goes to stdout."""
import hashlib
import os
import re
import subprocess
import sys


def network(ssid: bytes, password: bytes) -> bytes:
    if not 1 <= len(ssid) <= 32:
        raise ValueError('HATCHNET_SSID must contain 1–32 bytes')
    if re.fullmatch(rb'[0-9a-fA-F]{64}', password):
        psk = password
    elif 8 <= len(password) <= 63:
        psk = hashlib.pbkdf2_hmac('sha1', password, ssid, 4096, 32).hex().encode('ascii')
    else:
        raise ValueError('HATCHNET_PASS must contain 8–63 bytes or 64 hex digits')
    # Hex SSIDs do not require quoting or escaping in wpa_supplicant.conf.
    return (b'network={\n    ssid=' + ssid.hex().encode('ascii') +
            b'\n    key_mgmt=WPA-PSK\n    proto=RSN\n    psk=' + psk + b'\n}\n')


if __name__ == '__main__':
    recipient = sys.argv[1]
    if not re.fullmatch(r'age1[a-z0-9]{58}', recipient):
        sys.exit('Use a dedicated X25519 age recipient for this boot')
    try:
        config = network(os.environb[b'HATCHNET_SSID'], os.environb[b'HATCHNET_PASS'])
    except (KeyError, ValueError) as error:
        sys.exit(str(error))
    subprocess.run(['age', '-r', recipient], input=config, check=True,
                   env={'PATH': os.environ['PATH']})
