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
    def test_translated_thin_accents_and_antialiased_text_match(self):
        analyzer_tree = ast.parse(Path('scripts/smoke-rust-gui.py').read_text())
        analyzer = next(n for n in analyzer_tree.body if isinstance(n, ast.FunctionDef) and n.name == 'analyze_hatos_ui_pixels')
        namespace = {}
        exec(compile(ast.Module(body=[analyzer], type_ignores=[]), '<analyzer>', 'exec'), namespace)
        measure = load_function('measure_ui_pixels')
        measure.__globals__['ui_metrics'] = type('Analyzer', (), namespace)
        compare = load_function('compare_metrics')
        width, height = 32, 32
        def frame(dx, dy):
            pixels = bytearray(width * height * 3)
            for x in range(4, 24):
                for y, color in [(4, (40, 200, 150)), (12, (220, 220, 220)), (13, (175, 175, 175))]:
                    i = ((y + dy) * width + x + dx) * 3
                    pixels[i:i + 3] = bytes(color)
            return bytes(pixels)
        def sample(dx, dy):
            metrics = measure(width, height, frame(dx, dy))
            return {'apps': {'notes': {**metrics, 'cold_start_ms': 10, 'focus_ms': 10}}}
        baseline = sample(0, 0)
        self.assertGreater(baseline['apps']['notes']['mint_pixels'], 0)
        self.assertGreater(baseline['apps']['notes']['light_text'], 0)
        for dx, dy in [(2, 0), (0, 2), (-2, -2)]:
            with self.subTest(dx=dx, dy=dy):
                self.assertEqual(compare(sample(dx, dy), baseline), [])
                for metric in ('mint_pixels', 'light_text'):
                    self.assertEqual(sample(dx, dy)['apps']['notes'][metric], baseline['apps']['notes'][metric])

    def test_metrics_reject_truncated_payload(self):
        measure = load_function('measure_ui_pixels')
        with self.assertRaisesRegex(ValueError, 'payload'):
            measure(2, 2, b'')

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
