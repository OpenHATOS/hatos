import ast
from pathlib import Path
import unittest


def load_function(name):
    source = Path('scripts/smoke-launcher.py').read_text()
    tree = ast.parse(source)
    function = next(node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name == name)
    namespace = {"statistics": __import__("statistics")}
    exec(compile(ast.Module(body=[function], type_ignores=[]), '<comparison>', 'exec'), namespace)
    return namespace[name]


class ComparisonTest(unittest.TestCase):
    def test_equal_and_half_mint(self):
        compare = load_function('compare_metrics')
        baseline = {'apps': {'notes': {'mint_pixels': 100, 'light_text': 100, 'cold_start_ms': 100, 'focus_ms': 100}}}
        self.assertEqual(compare(baseline, baseline), [])
        changed = {'apps': {'notes': {'mint_pixels': 50, 'light_text': 100, 'cold_start_ms': 100, 'focus_ms': 100}}}
        self.assertTrue(compare(changed, baseline))

    def test_missing_app_and_slow_focus_fail(self):
        compare = load_function('compare_metrics')
        baseline = {'apps': {'notes': {'mint_pixels': 100, 'light_text': 100, 'cold_start_ms': 100, 'focus_ms': 100}}}
        self.assertTrue(compare({'apps': {}}, baseline))
        slow = {'apps': {'notes': {'mint_pixels': 100, 'light_text': 100, 'cold_start_ms': 100, 'focus_ms': 351}}}
        self.assertTrue(compare(slow, baseline))

    def test_latency_requires_both_limits_to_be_exceeded(self):
        compare = load_function('compare_metrics')
        baseline = {'apps': {'notes': {'mint_pixels': 100, 'light_text': 100, 'cold_start_ms': 100, 'focus_ms': 100}}}
        actual = {'apps': {'notes': {'mint_pixels': 100, 'light_text': 100, 'cold_start_ms': 350, 'focus_ms': 151}}}
        self.assertEqual(compare(actual, baseline), [])
        actual['apps']['notes']['focus_ms'] = 351
        self.assertTrue(compare(actual, baseline))

    def test_three_samples_use_median_latencies(self):
        median = load_function('median_metrics')
        samples = [{'apps': {'notes': {'mint_pixels': 100, 'light_text': 50, 'cold_start_ms': c, 'focus_ms': f}}} for c, f in [(30, 90), (10, 10), (20, 30)]]
        result = median(samples)['apps']['notes']
        self.assertEqual(result['cold_start_ms'], 20)
        self.assertEqual(result['focus_ms'], 30)

    def test_incomplete_baseline_rejected(self):
        compare = load_function('compare_metrics')
        self.assertTrue(compare({'apps': {}}, {'apps': {}}))

if __name__ == '__main__':
    unittest.main()
