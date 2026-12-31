import unittest

from frame_pacing import score
from playback import metrics


def submitted(frame, clock, us):
    return (f"Submitted {frame} clock={clock} epoch=2 size=960x640 slot=Some(1) "
            f"readbacks=0 uploads=0 elapsed_us={us}")


class PlaybackTiming(unittest.TestCase):
    def test_pacing_counts_skips_but_times_only_distinct_pictures_after_startup(self):
        project = {"duration": 50, "fps": {"numerator": 25, "denominator": 1}}
        trace = "\n".join([
            "Decoder ffmpeg", "Opened project (50 frames, 1 tracks, 1 clips)",
            "Play 0 elapsed_us=100000", submitted(0, 0, 110000), submitted(2, 2, 190000),
            submitted(25, 25, 1110000), submitted(25, 26, 1140000),
            submitted(26, 27, 1145000), submitted(28, 28, 1230000),
            submitted(49, 49, 2070000), "Seek 49", submitted(49, 49, 2110000),
            "Preview reader_seeks=1 sync_fallback_frames=0",
            "Submitted 8 frames, readbacks=0 uploads=0",
        ])
        result = score(trace, project, None)
        self.assertEqual(result["size"], "960x640")
        self.assertEqual(result["missing"], 44)
        self.assertEqual(result["first_ms"], 90)
        self.assertEqual(result["median_offset_ms"], 10)
        self.assertEqual(result["audio_ahead"], 1)
        self.assertEqual(result["over60"], 2)
        self.assertEqual((result["gap_from"], result["gap_to"]), (28, 49))
        self.assertAlmostEqual(result["error_ms"], (5 + 45 + 800) / 3, places=3)

    def test_short_trial_reports_the_actual_preview_size_and_stops_at_the_boundary(self):
        project = {"duration": 400, "fps": {"numerator": 30_000, "denominator": 1001},
                   "resolution": [1920, 1080]}
        trace = "\n".join([
            "Decoder ffmpeg", "Opened project (400 frames, 1 tracks, 1 clips)",
            "Play 0 elapsed_us=0", submitted(1, 1, 35000), submitted(30, 30, 1001000),
            submitted(31, 31, 1034367), submitted(60, 60, 2000000),
            "Preview reader_seeks=1 sync_fallback_frames=0",
            "Submitted 4 frames, readbacks=0 uploads=0",
        ]).replace("960x640", "1280x720")
        result = score(trace, project, 2)
        self.assertEqual(result["size"], "1280x720")
        self.assertEqual(result["missing"], 56)
        self.assertEqual(result["after_window"], 0)
        late = score(trace.replace("Submitted 60 ", "Submitted 59 "), project, 2)
        self.assertEqual((late["new"], late["after_window"], late["missing"]), (3, 1, 55))
        self.assertEqual(result["intervals"], 1)
        self.assertLess(result["error_ms"], 0.001)
        with self.assertRaisesRegex(ValueError, "size change"):
            score(trace.replace("1280x720", "1920x1080", 1), project, 2)

    def test_park_after_the_last_timed_picture(self):
        def measure(penultimate, *ending):
            trace = "\n".join([
                "Decoder ffmpeg", "Play 0 elapsed_us=0",
                submitted(1, 1, 40000), submitted(3, 3, 120000),
                penultimate, *ending, "Submitted 4 frames, readbacks=0 uploads=0",
            ])
            return metrics(trace, "ffmpeg", 0.2, False, final=4, gap_at=2)

        previous = submitted(3, 5, 201000)
        last = submitted(4, 4, 240000)
        result = measure(previous, "Seek 4", last)
        self.assertEqual(result["target_gap_ms"], 80)
        self.assertEqual(result["last_frame"], 3)
        with self.assertRaisesRegex(ValueError, "clock went backwards"):
            measure(submitted(3, 5, 199000), "Seek 4", last)
        with self.assertRaisesRegex(ValueError, "clock went backwards"):
            measure(previous, last, "Seek 4")
