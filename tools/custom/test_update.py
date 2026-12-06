#!/usr/bin/env python3
"""Run updater regressions without fetching releases or installing any application."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


UPDATE = Path(__file__).with_name('update.sh')
LOCAL_MANIFEST = UPDATE.parent.parent / 'local-manifest.sh'


class UpdateTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='hylki-update-test-')
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        self.repo = root / 'checkout'
        self.repo.mkdir()
        self.home = root / 'home'
        self.home.mkdir()
        self.log = root / 'commands'
        self.env = dict(os.environ, HOME=str(self.home), TEST_LOG=str(self.log),
                        GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)
        self.git('init', '-q', '-b', 'main')
        self.git('config', 'user.name', 'Updater Test')
        self.git('config', 'user.email', 'test@example.invalid')
        self.git('config', 'commit.gpgsign', 'false')
        (self.repo / 'source.txt').write_text('custom checkout\n')
        tools = self.repo / 'tools'
        custom = tools / 'custom'
        custom.mkdir(parents=True)
        shutil.copyfile(UPDATE, custom / 'update.sh')
        (custom / 'BASE').write_text('v1.0.0\n')
        (self.repo / '.gitignore').write_text('cargo-sources.json\n')
        (self.repo / 'io.github.mtharpe.Hylki.yml').write_text(
            'modules:\n  - name: hylki\n    sources:\n'
            '      - type: git\n'
            '        url: https://github.com/hyprlab/hylki.git\n'
            '        tag: v1.0.0\n'
            f'        commit: {"0" * 40}\n'
            '      - cargo-sources.json\n')
        (tools / 'cargo-sources.py').write_text(
            "import os, subprocess\nfrom pathlib import Path\n"
            "Path('cargo-sources.json').write_text('[]')\n"
            "checkout = Path(os.environ['TEST_CHECKOUT'])\n"
            "if os.environ.get('TEST_MUTATION') == 'dirty':\n"
            "    (checkout / 'source.txt').write_text('uncommitted changes')\n"
            "    (checkout / 'tools/custom/BASE').write_text('v9.9.9\\n')\n"
            "if os.environ.get('TEST_MUTATION') == 'branch':\n"
            "    subprocess.run(['git', '-C', str(checkout), 'checkout', '-q', 'other-work'], check=True)\n")
        shutil.copyfile(LOCAL_MANIFEST, tools / 'local-manifest.sh')
        build = custom / 'build.sh'
        build.write_text('#!/bin/sh\n'
                         'source_dir=$(sed -n \'s/^        path: //p\' '
                         '"$HOME/.cache/hylki-build/io.github.mtharpe.Hylki.local.yml")\n'
                         'echo "build $(cat "$source_dir/source.txt")" >> "$TEST_LOG"\n'
                         'echo "source $source_dir" >> "$TEST_LOG"\n'
                         '[ "${TEST_FAIL_BUILD:-}" != 1 ]\n')
        build.chmod(0o755)
        self.git('add', '.')
        self.git('commit', '-qm', 'fixture')
        self.git('tag', 'v1.0.0')
        upstream = root / 'upstream.git'
        self.git('clone', '-q', '--bare', str(self.repo), str(upstream))
        self.git('remote', 'add', 'upstream', str(upstream))
        binaries = root / 'bin'
        binaries.mkdir()
        for command in ('flatpak', 'notify-send'):
            fake = binaries / command
            fake.write_text(f'#!/bin/sh\necho "{command} $*" >> "$TEST_LOG"\n')
            fake.chmod(0o755)
        self.env['PATH'] = str(binaries) + os.pathsep + self.env['PATH']
        self.env['TEST_CHECKOUT'] = str(self.repo)

    def git(self, *args):
        return subprocess.run(['git', '-C', str(self.repo), *args], env=self.env,
                              check=True, capture_output=True, text=True).stdout.strip()

    def update(self, force=False):
        return subprocess.run(['bash', 'tools/custom/update.sh', *(['--force'] if force else [])],
                              cwd=self.repo, env=self.env, capture_output=True, text=True,
                              timeout=20)

    def assert_refused(self, result):
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        commands = self.log.read_text() if self.log.exists() else ''
        self.assertNotIn('build ', commands)
        self.assertNotIn('flatpak ', commands)
        self.assertFalse((self.home / '.cache/hylki-build/INSTALLED').exists())

    def test_forced_build_refuses_another_branch(self):
        self.git('checkout', '-qb', 'other-work')
        self.assert_refused(self.update(force=True))
        self.assertEqual(self.git('branch', '--show-current'), 'other-work')

    def test_retry_refuses_another_branch(self):
        self.git('checkout', '-qb', 'other-work')
        self.assert_refused(self.update())

    def test_detached_head_is_refused(self):
        self.git('checkout', '-q', '--detach')
        self.assert_refused(self.update(force=True))

    def test_tracked_changes_are_refused(self):
        (self.repo / 'tools/custom/build.sh').write_text('# changed locally\n')
        self.assert_refused(self.update(force=True))

    def test_staged_changes_are_refused(self):
        (self.repo / 'tools/custom/build.sh').write_text('# staged locally\n')
        self.git('add', 'tools/custom/build.sh')
        self.assert_refused(self.update())

    def test_untracked_sources_are_refused(self):
        (self.repo / 'untracked.rs').write_text('// local source\n')
        self.assert_refused(self.update(force=True))

    def test_clean_custom_branch_builds_for_force_and_retry(self):
        for force in (False, True):
            with self.subTest(force=force):
                result = self.update(force=force)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn('build custom checkout', self.log.read_text())
                self.assertEqual((self.home / '.cache/hylki-build/INSTALLED').read_text(),
                                 'v1.0.0\n')
                self.assertEqual(self.git('status', '--porcelain'), '')
                self.assertEqual(list((self.home / '.cache/hylki-build').glob('source.*')), [])

    def test_installed_version_is_a_noop(self):
        installed = self.home / '.cache/hylki-build/INSTALLED'
        installed.parent.mkdir(parents=True)
        installed.write_text('v1.0.0\n')
        installed.with_name('INSTALLED_COMMIT').write_text(self.git('rev-parse', 'HEAD') + '\n')
        result = self.update()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.log.exists())

    def test_new_fork_commit_rebuilds_even_without_an_upstream_release(self):
        result = self.update()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        first_commit = self.git('rev-parse', 'HEAD')
        (self.repo / 'feature.txt').write_text('new feature\n')
        self.git('add', 'feature.txt')
        self.git('commit', '-qm', 'new feature')
        next_commit = self.git('rev-parse', 'HEAD')
        self.assertNotEqual(first_commit, next_commit)
        result = self.update()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.log.read_text().count('build custom checkout'), 2)
        marker = self.home / '.cache/hylki-build/INSTALLED_COMMIT'
        self.assertEqual(marker.read_text(), next_commit + '\n')

    def test_edits_during_build_do_not_change_sources_or_installed_version(self):
        self.env['TEST_MUTATION'] = 'dirty'
        result = self.update(force=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('build custom checkout', self.log.read_text())
        self.assertNotIn('build uncommitted changes', self.log.read_text())
        self.assertEqual((self.home / '.cache/hylki-build/INSTALLED').read_text(), 'v1.0.0\n')

    def test_switching_branches_during_build_does_not_change_sources(self):
        self.git('checkout', '-qb', 'other-work')
        (self.repo / 'source.txt').write_text('another branch\n')
        self.git('add', 'source.txt')
        self.git('commit', '-qm', 'other work')
        self.git('checkout', '-q', 'main')
        self.env['TEST_MUTATION'] = 'branch'
        result = self.update(force=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('build custom checkout', self.log.read_text())
        self.assertNotIn('build another branch', self.log.read_text())

    def test_failed_build_is_retried_without_marking_it_installed(self):
        self.env['TEST_FAIL_BUILD'] = '1'
        result = self.update()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.home / '.cache/hylki-build/INSTALLED').exists())
        self.assertNotIn('flatpak install', self.log.read_text())
        self.assertEqual(list((self.home / '.cache/hylki-build').glob('source.*')), [])
        del self.env['TEST_FAIL_BUILD']
        result = self.update()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.log.read_text().count('build custom checkout'), 2)
        self.assertEqual((self.home / '.cache/hylki-build/INSTALLED').read_text(), 'v1.0.0\n')

    def test_switching_branches_during_fetch_does_not_merge_other_work(self):
        self.git('branch', 'other-work')
        other_commit = self.git('rev-parse', 'other-work')
        self.git('checkout', '-qb', 'release', 'v1.0.0')
        (self.repo / 'release.txt').write_text('new release\n')
        self.git('add', 'release.txt')
        self.git('commit', '-qm', 'release')
        self.git('tag', 'v1.0.1')
        self.git('push', '-q', 'upstream', 'refs/tags/v1.0.1')
        self.git('checkout', '-q', 'main')
        main_commit = self.git('rev-parse', 'main')
        self.env['TEST_REAL_GIT'] = shutil.which('git', path=self.env['PATH'])
        wrapper = Path(self.tmp.name) / 'bin/git'
        wrapper.write_text(
            '#!/bin/sh\n'
            'case " $* " in *" fetch "*)\n'
            '  "$TEST_REAL_GIT" "$@" || exit $?\n'
            '  exec "$TEST_REAL_GIT" -C "$TEST_CHECKOUT" checkout -q other-work;;\n'
            'esac\nexec "$TEST_REAL_GIT" "$@"\n')
        wrapper.chmod(0o755)
        self.assert_refused(self.update())
        self.assertEqual(self.git('branch', '--show-current'), 'other-work')
        self.assertEqual(self.git('rev-parse', 'other-work'), other_commit)
        self.assertEqual(self.git('rev-parse', 'main'), main_commit)
        self.assertEqual(self.git('status', '--porcelain'), '')

    def test_conflicting_release_restores_main_without_installing(self):
        (self.repo / 'source.txt').write_text('fork edit\n')
        self.git('add', 'source.txt')
        self.git('commit', '-qm', 'fork edit')
        before = self.git('rev-parse', 'HEAD')
        self.git('checkout', '-qb', 'release', 'v1.0.0')
        (self.repo / 'source.txt').write_text('upstream edit\n')
        self.git('add', 'source.txt')
        self.git('commit', '-qm', 'upstream edit')
        self.git('tag', 'v1.0.1')
        self.git('push', '-q', 'upstream', 'refs/tags/v1.0.1')
        self.git('checkout', '-q', 'main')
        self.assert_refused(self.update())
        self.assertEqual(self.git('rev-parse', 'HEAD'), before)
        self.assertEqual(self.git('status', '--porcelain'), '')
        self.assertEqual((self.repo / 'source.txt').read_text(), 'fork edit\n')

    def test_new_release_is_merged_without_rewriting_fork_history(self):
        (self.repo / 'fork.txt').write_text('fork changes\n')
        self.git('add', 'fork.txt')
        self.git('commit', '-qm', 'fork features')
        fork_commit = self.git('rev-parse', 'HEAD')
        self.git('checkout', '-qb', 'release', 'v1.0.0')
        (self.repo / 'release.txt').write_text('upstream release\n')
        self.git('add', 'release.txt')
        self.git('commit', '-qm', 'new release')
        self.git('tag', 'v1.0.1')
        self.git('push', '-q', 'upstream', 'refs/tags/v1.0.1')
        self.git('checkout', '-q', 'main')
        result = self.update()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.git('merge-base', '--is-ancestor', fork_commit, 'HEAD')
        self.assertEqual((self.repo / 'fork.txt').read_text(), 'fork changes\n')
        self.assertEqual((self.repo / 'tools/custom/BASE').read_text(), 'v1.0.1\n')
        self.assertEqual((self.home / '.cache/hylki-build/INSTALLED').read_text(), 'v1.0.1\n')
        self.assertEqual(self.git('status', '--porcelain'), '')


if __name__ == '__main__':
    unittest.main()
