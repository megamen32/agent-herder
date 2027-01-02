import asyncio
import unittest
from types import SimpleNamespace

from fast_agent_herder import patch, wait_seconds


class LauncherTest(unittest.TestCase):
    def test_wait_uses_numeric_retry_after_and_spreads_retries(self):
        for header, spread, expected in [
            ("2.5", 0.0, 3.5),
            ("2.5", 0.5, 5.5),
            ("0", 0.5, 3),
            ("-1", 0.0, 1),
            ("1000", 0.0, 601),
            (None, 0.5, 20),
            ("invalid", 0.5, 20),
        ]:
            with self.subTest(header=header, spread=spread):
                self.assertEqual(wait_seconds(header, 20, spread), expected)

    def test_patch_passes_the_chosen_wait_to_fast_agent(self):
        waits = []

        class Llm:
            def _retry_wait_seconds(self, attempt):
                return 10 * 2**attempt

            async def _wait_before_retry(self, error, *, attempt, retries, wait_time):
                waits.append((error, attempt, retries, wait_time))

        patch(Llm, spread=lambda: 0.5)
        llm = Llm()
        error = SimpleNamespace(response=SimpleNamespace(headers={"retry-after": "2"}))
        no_header = RuntimeError("no response")

        async def run():
            await llm._wait_before_retry(error, attempt=1, retries=3)
            await llm._wait_before_retry(no_header, attempt=1, retries=3)
            await llm._wait_before_retry(error, attempt=1, retries=3, wait_time=7)

        asyncio.run(run())
        self.assertEqual(waits, [(error, 1, 3, 5), (no_header, 1, 3, 20), (error, 1, 3, 7)])
