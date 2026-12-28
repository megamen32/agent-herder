import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('check_runners', Path(__file__).with_name('check-runners.py'))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


class Mismatches(unittest.TestCase):
    def test_a_runner_on_another_binary_is_reported(self):
        for running, expected in [
            ({}, []),
            ({'a': 'x', 'b': 'x'}, []),
            ({'a': 'x', 'b': 'y'}, ['b']),
            ({'b': 'y', 'a': 'z'}, ['a', 'b']),
        ]:
            self.assertEqual(check.mismatches(running, 'x'), expected, running)


if __name__ == '__main__':
    unittest.main()
