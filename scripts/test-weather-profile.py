#!/usr/bin/env python3
"""Offline regression tests for weather-profile.py. No viewer required."""
from pathlib import Path
import runpy
import tempfile
import unittest

profile = runpy.run_path(str(Path(__file__).with_name("weather-profile.py")))
SAMPLE = "perf summary: gpu=7.2 g_weather=0.04 g_clouds=0.6 g_wet_ground=0.0\n"
WARM = "perf summary: gpu=99 g_weather=70\n" * profile["WARMUP"]


class WeatherProfileTests(unittest.TestCase):
    def read(self, text, scene="base"):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "demo.log"
            path.write_text(text, encoding="utf-8")
            return profile["read"](path, scene)

    def test_transition_discards_earlier_samples_and_warmup(self):
        for scene, state in [("weather-off", "off"), ("falling-off", "on")]:
            with self.subTest(scene=scene):
                marker = profile["TRANSITIONS"][scene]
                result = self.read(WARM * 3 + marker + " 360\nperf settings: weather_surfaces=" + state + "\n" + WARM + SAMPLE, scene)
                self.assertEqual(result["samples"], 1)
                self.assertEqual(result["gpu"], 7.2)
                self.assertEqual(result["g_clouds"], 0.6)

    def test_missing_switch_or_wrong_state_fails(self):
        with self.assertRaisesRegex(ValueError, "missing transition"):
            self.read(WARM + SAMPLE, "weather-off")
        with self.assertRaisesRegex(ValueError, "expected off"):
            self.read("main switch off at frame 360\nperf settings: weather_surfaces=on\n" + WARM + SAMPLE, "weather-off")

    def test_transition_requires_fresh_applied_settings(self):
        for prefix in ["", "perf settings: weather_surfaces=on\n"]:
            with self.assertRaisesRegex(ValueError, "expected on"):
                self.read(prefix + "Falling card off at frame 360\n" + WARM + SAMPLE, "falling-off")

    def test_pipeline_compilation_restarts_warmup(self):
        pending = WARM + SAMPLE + "compiling the pipelines for 1 sample(s)\n" + WARM
        with self.assertRaisesRegex(ValueError, "pipelines"):
            self.read(pending)
        ready = pending + "pipelines for 1 sample(s), ready in 212 ms\n"
        self.assertEqual(self.read(ready + WARM + SAMPLE)["samples"], 1)

    def test_failed_pipeline_invalidates_even_a_complete_sample_window(self):
        with self.assertRaisesRegex(ValueError, "renderer failed"):
            self.read(WARM + SAMPLE + "wgpu error: pipeline 'rain wet ground' not made\n")

    def test_missing_or_zero_gpu_time_is_not_a_measurement(self):
        self.assertEqual(self.read(WARM + "perf summary: fps=60\nperf summary: gpu=0\n")["samples"], 0)


if __name__ == "__main__":
    unittest.main()
