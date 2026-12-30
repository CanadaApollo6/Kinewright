import unittest

from playback import metrics


def submitted(frame, clock, us):
    return (f"Submitted {frame} clock={clock} epoch=2 size=960x640 slot=Some(1) "
            f"readbacks=0 uploads=0 elapsed_us={us}")


class PlaybackTiming(unittest.TestCase):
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
