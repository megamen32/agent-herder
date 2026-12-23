import unittest

from chatgpt_chain_stand import verdict


def send(chat, reply):
    return {"chat": chat, "reply": reply}


STEPS = [send("w", f"ответ\n\nШАГ {n} ГОТОВ") for n in (1, 2, 3)]
ROLE = send("p", "ГОТОВ")
REPORT = send("p", "ГОТОВ")


class Verdict(unittest.TestCase):
    def test_a_chain_is_complete_with_each_step_once_and_one_report(self):
        cases = [
            ([ROLE, *STEPS, REPORT], []),
            ([ROLE, *STEPS], ["0 reports to the parent"]),
            ([ROLE, *STEPS, REPORT, REPORT], ["2 reports to the parent"]),
            ([ROLE, *STEPS[:2], REPORT], ["ШАГ 3 ГОТОВ: 0 answers"]),
            ([ROLE, *STEPS, STEPS[1], REPORT], ["ШАГ 2 ГОТОВ: 2 answers"]),
            ([ROLE, *STEPS, REPORT, send("leader", "ШАГ 1 ГОТОВ")], []),
        ]
        for sends, wrong in cases:
            self.assertEqual(verdict(sends, "w", "p"), wrong)


if __name__ == "__main__":
    unittest.main()
