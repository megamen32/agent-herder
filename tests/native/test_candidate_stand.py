import unittest
from candidate_stand import fixture_path


class CandidateStandTest(unittest.TestCase):
    def test_current_node_precedes_system_legacy_node(self):
        self.assertEqual(fixture_path().split(':')[0], '/usr/local/bin')
