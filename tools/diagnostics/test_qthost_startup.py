import runpy
import unittest
from pathlib import Path


timings = runpy.run_path(str(Path(__file__).with_name('qthost-startup.py')))['timings']


def launch():
    stages = '\n'.join(f'pengudroid launch stage: {n}/25 STAGE... (at {(n-1)*10} ms)'
                       for n in range(1, 26))
    return (stages + '\npengudroid startup detail: activity.make_visible_and_attach '
            'took 5 ms (at 250 ms, mono_ms=5250)\n'
            'info: startup qt: first guest root swap mono_us=5500500 since_import_us=10000\n')


class StartupTimingTest(unittest.TestCase):
    def test_separate_clocks_and_overlapping_inventory(self):
        data = timings('startup qt: main mono_ms=4000\n'
                       'startup qt: daemon requested at 100 ms\n'
                       'startup qt: QML loaded at 650 ms\n'
                       'startup qt: camera inventory took 600 ms, waited 2 ms\n'
                       'startup qt: daemon connected at 685 ms\n'
                       'startup qt: spawn guest mono_ms=4900\n' + launch())
        self.assertEqual(data['Qt main -> spawn'], 900)
        self.assertEqual(data['spawn -> Android timer'], 100)
        self.assertEqual(data['Qt main -> swap (total)'], 1500.5)
        self.assertEqual(data['  camera wait'], 2)
        self.assertEqual(data['  daemon request -> QML ready'], 550)
        self.assertEqual(data['  QML ready -> daemon link'], 35)
        self.assertEqual(data['25 start/resume to attach'], 10)
        self.assertEqual(data['attach -> swap'], 250.5)

    def test_parallel_analysis_is_not_added_to_the_critical_path(self):
        data = timings(launch() + 'pengudroid startup detail: apk.analyze took 50 ms '
                       '(at 120 ms, mono_ms=5120)\n'
                       'pengudroid startup detail: apk.wait_analysis took 0 ms '
                       '(at 145 ms, mono_ms=5145)\n')
        self.assertEqual(data['  apk.analyze'], 50)
        self.assertEqual(data['  apk.wait_analysis'], 0)
        self.assertEqual(data['Android timer -> swap (total)'], 500.5)

    def test_early_vm_overlap_excludes_wait_and_clips_at_vm_end(self):
        log = ('startup qt: main mono_ms=4000\n'
               'startup qt: spawn guest mono_ms=4900\n'
               'startup qt: QML loaded at 1075 ms\n'
               'startup qt: window ready at 1090 ms\n'
               'pengudroid startup detail: art.create_java_vm took 10 ms (at 80 ms, mono_ms=5080)\n'
               'pengudroid startup detail: qt.await_window took 10 ms (at 90 ms, mono_ms=5090)\n'
               + launch())
        data = timings(log)
        self.assertEqual(data['  VM before QML ready'], 5)
        self.assertEqual(data['  VM before window ready'], 10)
        self.assertEqual(data['  qt.await_window'], 10)
        self.assertEqual(timings(log.replace('1075 ms', '950 ms'))['  VM before QML ready'], 0)
        with self.assertRaises(ValueError):
            timings(log.replace('1090 ms', '900 ms'))

    def test_old_host_cannot_measure_time_before_android(self):
        data = timings(launch())
        self.assertNotIn('Qt main -> swap (total)', data)
        self.assertEqual(data['Android timer -> swap (total)'], 500.5)

    def test_incomplete_mixed_and_nonmonotonic(self):
        log = launch()
        for broken in (log + log, log.replace('8/25', '9/25'), log.replace('at 40', 'at 80'),
                       log.replace('mono_us=5500500', 'mono_us=4200000'), log.split('info:')[0]):
            with self.assertRaises(ValueError):
                timings(broken)


if __name__ == '__main__':
    unittest.main()
