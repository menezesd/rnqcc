"""Check the QEMU keyboard handshake without booting a guest."""

import json
import socket
import unittest

from linux_arm64_devices import send_key


class KeyboardMonitor(unittest.TestCase):
    def exchange(self, reply):
        client, monitor = socket.socketpair()
        with client, monitor:
            monitor.sendall(b'{"QMP": {}}\r\n{"return": {}}\r\n{"event": "RESUME"}\r\n' + reply)
            monitor.shutdown(socket.SHUT_WR)
            # Force the reader to assemble replies across multiple reads.
            with client.makefile("rwb", buffering=4) as qmp:
                send_key(qmp)
            client.shutdown(socket.SHUT_WR)
            with monitor.makefile("rb") as commands:
                return [json.loads(line) for line in commands]

    def test_negotiates_before_sending_key(self):
        self.assertEqual(self.exchange(b'{"return": {}}\r\n'), [
            {"execute": "qmp_capabilities"},
            {"execute": "send-key", "arguments": {"keys": [{"type": "qcode", "data": "a"}]}},
        ])

    def test_event_does_not_acknowledge_key(self):
        with self.assertRaisesRegex(RuntimeError, "disconnected"):
            self.exchange(b"")

    def test_monitor_error_is_reported(self):
        with self.assertRaisesRegex(RuntimeError, "CommandNotFound"):
            self.exchange(b'{"error": {"class": "CommandNotFound"}}\r\n')
