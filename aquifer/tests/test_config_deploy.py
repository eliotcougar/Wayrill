"""Transactional config tests. Real file operations; no host/server services."""
from pathlib import Path
import json
import os
import sys
import tempfile
import time
import types
import unittest
from unittest.mock import patch


def load_deployment():
    root = Path(__file__).resolve().parents[1] / 'src-tauri/resources'
    source = (root / 'config_deploy.py').read_bytes() + b'\n' + (root / 'server_actions.py').read_bytes()
    namespace = {'__name__': 'test_deploy', 'SOURCE': source}
    with patch.dict(sys.modules, {'fcntl': types.SimpleNamespace(LOCK_EX=2, LOCK_NB=4, flock=lambda *args: None)}):
        exec(compile(source, '<deployment-tests>', 'exec'), namespace)
    return namespace


class DeploymentTests(unittest.TestCase):
    def test_upload_is_only_offered_after_systemd_accepts_the_expiring_lease(self):
        ns = load_deployment()
        calls = []
        def capture(args, timeout=15):
            calls.append(args)
            return types.SimpleNamespace(returncode=1 if len(calls) == 1 else 0)
        ns['capture'] = capture
        with self.assertRaises(ns['ActionError']) as failure:
            ns['deploy_prepare_upload'](1234, 5678)
        self.assertEqual(failure.exception.code, 'CONFIG_UPLOAD')
        path = ns['deploy_prepare_upload'](1234, 5678)
        lease = ns['CONFIG_UPLOAD_PATH'].fullmatch(path)[1]
        args = calls[-1]
        self.assertIn('--unit=' + lease, args)
        self.assertIn('--property=RuntimeDirectory=' + lease, args)
        self.assertIn('--property=RuntimeDirectoryMode=0700', args)
        self.assertIn('--uid=1234', args)
        self.assertIn('--gid=5678', args)
        self.assertEqual(args[-2:], ['/bin/sleep', '300'])

    def test_release_stops_only_a_consumed_upload_owned_by_the_connected_account(self):
        ns = load_deployment()
        calls = []
        ns['capture'] = lambda args, timeout: calls.append(args)
        lease = 'wayrill-config-' + 'a' * 32
        path = '/run/' + lease + '/candidate.json'
        directory = types.SimpleNamespace(st_mode=0o40700, st_uid=1234)
        release = ns['deploy_release_upload']
        with patch.object(os, 'lstat', return_value=directory), patch.object(os.path, 'lexists', return_value=True):
            release(path, 1234)
        with patch.object(os, 'lstat', return_value=directory), patch.object(os.path, 'lexists', return_value=False):
            release(path, 5678)
            release('/run/other.service/candidate.json', 1234)
            self.assertEqual(calls, [])
            release(path, 1234)
        self.assertEqual(calls, [['systemctl', 'stop', '--no-block', '--', lease + '.service']])

    def setUp(self):
        self.ns = load_deployment()
        self.validate_with_xray = self.ns['deploy_test']
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        # deploy_target returns canonical paths, including on short-alias TEMP roots.
        self.base = Path(self.folder.name).resolve()
        self.target = self.base / 'config.json'
        self.original = b'{"outbounds":[{"protocol":"freedom"}]}\r\n'
        self.candidate = b'{"outbounds":[{"protocol":"blackhole"}]}'
        self.target.write_bytes(self.original)
        self.context = dict(path=str(self.target), target=str(self.target), fingerprint='context', service='xray.service')
        self.identifier = 'a' * 32
        self.plan_id = 'b' * 32
        self.directory = self.base / self.identifier
        self.directory.mkdir()
        self.plan_dir = self.base / 'config-plans' / self.plan_id
        self.plan_dir.mkdir(parents=True)
        (self.plan_dir / 'candidate.json').write_bytes(self.candidate)
        self.patch_globals = patch.dict(self.ns, BASE=str(self.base), boot_id=lambda: 'boot',
            deploy_sync=lambda *args: None, deploy_target=lambda *args: self.context,
            deploy_metadata=lambda *args: dict(uid=0, gid=0, mode=0o600, xattrs={}),
            deploy_test=lambda *args: (True, ['accepted'], '26.10.29'), deploy_restart=lambda *args: None,
            deploy_arm_boot_guard=lambda *args: None, deploy_disarm_boot_guard=lambda *args, **kwargs: None)
        self.patch_globals.start()
        self.addCleanup(self.patch_globals.stop)
        for name, value in [('O_NOFOLLOW', 0), ('fchown', lambda *args: None), ('fchmod', lambda *args: None)]:
            p = patch.object(os, name, value, create=True)
            p.start()
            self.addCleanup(p.stop)
        self.plan = dict(path=str(self.target), target=str(self.target), service='xray.service',
                         contextHash='context', bootId='boot', expiresAt=time.time() + 900,
                         sourceSha256=self.ns['deploy_digest'](self.original),
                         configSha256=self.ns['deploy_digest'](self.candidate),
                         sourceStamp=self.ns['deploy_read'](str(self.target))[1])
        self.write_plan()
        self.state = dict(id=self.identifier, action='applyConfig', state='running', logs=[], createdAt=int(time.time()), bootId='boot')
        self.request = dict(mode='start', id=self.identifier, action='applyConfig', planId=self.plan_id)

    def write_plan(self):
        (self.plan_dir / 'plan.json').write_text(json.dumps(self.plan), encoding='utf-8')

    def apply(self):
        def write():
            (self.directory / 'state.json').write_text(json.dumps(self.state), encoding='utf-8')
        self.ns['apply_config'](self.request, self.state, write)

    def test_success_keeps_exact_backup_and_commits_candidate(self):
        self.apply()
        self.assertEqual(self.target.read_bytes(), self.candidate)
        self.assertEqual((self.directory / 'config.backup').read_bytes(), self.original)
        journal = json.loads((self.directory / 'deployment.json').read_text(encoding='utf-8'))
        self.assertEqual(journal['phase'], 'committed')
        self.assertEqual(self.state['configResult']['rollback'], 'not-needed')
        with patch.dict(self.ns, deploy_restart=lambda *args: self.fail('Committed deployment must not be recovered')):
            self.ns['recover_config'](self.identifier)

    def test_failed_restart_restores_bytes_and_restarts_original(self):
        restarted = []
        def restart(service):
            restarted.append(self.target.read_bytes())
            if len(restarted) == 1:
                raise self.ns['ActionError']('CONFIG_RESTART', 'synthetic failure')
        with patch.dict(self.ns, deploy_restart=restart), self.assertRaises(self.ns['ActionError']) as error:
            self.apply()
        self.assertEqual(error.exception.code, 'CONFIG_RESTORED')
        self.assertEqual(restarted, [self.candidate, self.original])
        self.assertEqual(self.target.read_bytes(), self.original)
        self.assertEqual(self.state['configResult']['rollback'], 'succeeded')

    def test_detached_recovery_retries_restart_after_restoring_files(self):
        restarted = []

        def restart(service):
            restarted.append(self.target.read_bytes())
            if len(restarted) < 3:
                raise self.ns['ActionError']('CONFIG_RESTART', 'synthetic failure')

        with patch.dict(self.ns, deploy_restart=restart, RESTORE_RETRY_DELAYS=(0, 0)):
            with self.assertRaises(self.ns['ActionError']) as error:
                self.apply()
            self.assertEqual(error.exception.code, 'CONFIG_RESTART_PENDING')
            self.assertEqual(self.state['state'], 'running')
            self.assertEqual(self.state['configResult']['rollback'], 'pending')
            self.assertEqual(self.target.read_bytes(), self.original)
            self.ns['recover_config'](self.identifier, retry_restart=True)

        result = json.loads((self.directory / 'state.json').read_text(encoding='utf-8'))
        self.assertEqual(restarted, [self.candidate, self.original, self.original])
        self.assertEqual(result['state'], 'failed')  # The apply failed, rollback succeeded.
        self.assertEqual(result['configResult']['rollback'], 'succeeded')

    def test_unexpected_exception_also_restores_original(self):
        calls = []
        def restart(service):
            calls.append(service)
            if len(calls) == 1:
                raise RuntimeError('fixture')
        with patch.dict(self.ns, deploy_restart=restart), self.assertRaises(self.ns['ActionError']):
            self.apply()
        self.assertEqual(self.target.read_bytes(), self.original)

    def test_external_edit_after_install_is_not_overwritten_by_rollback(self):
        def restart(service):
            self.target.write_bytes(b'{"manual":true}')
            raise RuntimeError('fixture')
        with patch.dict(self.ns, deploy_restart=restart), self.assertRaises(self.ns['ActionError']) as error:
            self.apply()
        self.assertEqual(error.exception.code, 'CONFIG_ROLLBACK')
        self.assertEqual(self.target.read_bytes(), b'{"manual":true}')
        self.assertEqual((self.directory / 'config.backup').read_bytes(), self.original)

    def test_file_or_service_changes_expired_plans_and_reboot_block_apply(self):
        for change in ('file', 'service', 'expiry', 'boot'):
            with self.subTest(change=change):
                self.target.write_bytes(self.original)
                self.plan['sourceStamp'] = self.ns['deploy_read'](str(self.target))[1]
                self.plan.update(contextHash='context', bootId='boot', expiresAt=time.time() + 900)
                if change == 'file':
                    self.target.write_bytes(b'{}')
                elif change == 'service':
                    self.plan['contextHash'] = 'another'
                elif change == 'expiry':
                    self.plan['expiresAt'] = time.time() - 1
                else:
                    self.plan['bootId'] = 'previous-boot'
                self.write_plan()
                expected = self.target.read_bytes()
                with self.assertRaises(self.ns['ActionError']):
                    self.apply()
                self.assertEqual(self.target.read_bytes(), expected)
                self.assertFalse((self.directory / 'config.backup').exists())

    def test_revalidation_failure_does_not_backup_replace_or_restart(self):
        with patch.dict(self.ns, deploy_test=lambda *args: (False, ['invalid'], None),
                        deploy_restart=lambda *args: self.fail('Must not restart')), self.assertRaises(self.ns['ActionError']):
            self.apply()
        self.assertEqual(self.target.read_bytes(), self.original)
        self.assertFalse((self.directory / 'config.backup').exists())

    def test_external_edit_while_backing_up_is_preserved_without_restart(self):
        write = self.ns['deploy_write_private']
        def racing_write(path, data):
            write(path, data)
            self.target.write_bytes(b'{"manual":true}')
        with patch.dict(self.ns, deploy_write_private=racing_write, deploy_restart=lambda *args: self.fail('Must not restart')), self.assertRaises(self.ns['ActionError']):
            self.apply()
        self.assertEqual(self.target.read_bytes(), b'{"manual":true}')

    def test_recovery_after_worker_exit_restores_once(self):
        self.apply()
        journal_path = self.directory / 'deployment.json'
        journal = json.loads(journal_path.read_text(encoding='utf-8'))
        journal['phase'] = 'installed'
        journal_path.write_text(json.dumps(journal), encoding='utf-8')
        self.ns['recover_config'](self.identifier)
        self.assertEqual(self.target.read_bytes(), self.original)
        result = json.loads((self.directory / 'state.json').read_text(encoding='utf-8'))
        self.assertEqual(result['state'], 'failed')
        self.assertEqual(result['configResult']['rollback'], 'succeeded')
        with patch.dict(self.ns, deploy_restart=lambda *args: self.fail('Must not repeat recovery')):
            self.ns['recover_config'](self.identifier)

    def test_prepared_but_uninstalled_transaction_does_not_restart(self):
        self.apply()
        self.target.write_bytes(self.original)
        journal_path = self.directory / 'deployment.json'
        journal = json.loads(journal_path.read_text(encoding='utf-8'))
        journal['phase'] = 'prepared'
        journal_path.write_text(json.dumps(journal), encoding='utf-8')
        with patch.dict(self.ns, deploy_restart=lambda *args: self.fail('Untouched service must not restart')):
            self.ns['recover_config'](self.identifier)

    def test_validation_without_staging_leaves_no_plan_or_backup(self):
        request = dict(path=str(self.target), service='xray.service', configText=self.candidate.decode(),
                       expectedSha256=self.plan['sourceSha256'], stage=False)
        before = sorted(str(path.relative_to(self.base)) for path in self.base.rglob('*'))
        result = self.ns['validate_config'](request)
        self.assertTrue(result['valid'])
        self.assertIsNone(result['id'])
        self.assertEqual(before, sorted(str(path.relative_to(self.base)) for path in self.base.rglob('*')))
        self.assertEqual(self.target.read_bytes(), self.original)

    def test_validation_scrubs_credentials_and_caps_output(self):
        text = json.dumps({'id': 'fictional-id', 'password': 'fictional-password', 'privateKey': 'fictional-key'})
        result = self.ns['deploy_scrub']('fictional-id fictional-password fictional-key\n' + ('line\n' * 100), text)
        self.assertNotIn('fictional', '\n'.join(result))
        self.assertEqual(len(result), 40)

    def test_validation_scrubs_password_aliases_inline_keys_and_escaped_lists(self):
        values = {'pass': 'socks-pass', 'key': ['inline-key\nsecond-line'], 'shortIds': ['abcd1234'], 'decryption': 'fictional-private-mlkem'}
        diagnostic = json.dumps(values)
        result = '\n'.join(self.ns['deploy_scrub'](diagnostic, json.dumps(values)))
        for secret in ('socks-pass', 'inline-key', 'abcd1234', 'fictional-private-mlkem'):
            self.assertNotIn(secret, result)

    def test_validation_restores_target_environment_only_after_identity_drop(self):
        target_environment = {
            'PATH': '/attacker-controlled',
            'LD_PRELOAD': '/tmp/untrusted.so',
            'XRAY_LOCATION_ASSET': '/srv/xray/assets',
        }
        context = dict(pid=4321, uid=1234, gid=5678, groups=[5678, 9012],
                       executable='/usr/local/bin/xray', environment=target_environment)

        for separate_mount_namespace, uid in ((False, 1234), (True, 1234), (False, 0)):
            with self.subTest(separate_mount_namespace=separate_mount_namespace, uid=uid):
                observed = {}
                def memfd_create(*_args):
                    temporary = tempfile.TemporaryFile()
                    self.addCleanup(temporary.close)
                    return os.dup(temporary.fileno())
                def run(args, **kwargs):
                    observed.update(args=args, kwargs=kwargs)
                    fd = kwargs['pass_fds'][0]
                    with os.fdopen(os.dup(fd), encoding='utf-8') as source:
                        observed['target_environment'] = json.load(source)
                    kwargs['stdout'].write(b'Xray 26.11.9\n')
                    return types.SimpleNamespace(returncode=0)
                def readlink(path):
                    if path == '/proc/self/ns/mnt':
                        return 'self-namespace'
                    return 'target-namespace' if separate_mount_namespace else 'self-namespace'
                def which(command, *, path):
                    self.assertEqual(path, self.ns['DEPLOY_PRIVILEGED_ENVIRONMENT']['PATH'])
                    return '/usr/bin/' + command

                with patch.object(os, 'readlink', side_effect=readlink), \
                     patch.object(os, 'memfd_create', side_effect=memfd_create, create=True), \
                     patch.object(os, 'MFD_CLOEXEC', 0, create=True), \
                     patch.dict(sys.modules, {'resource': types.SimpleNamespace(
                         RLIMIT_FSIZE=1, RLIMIT_CPU=2, setrlimit=lambda *_args: None)}), \
                     patch('shutil.which', side_effect=which), patch('subprocess.run', side_effect=run):
                    candidate = b'{"log":{"access":"/var/log/xray/access.log","error":"/var/log/xray/error.log","loglevel":"info"}}'
                    valid, _, version = self.validate_with_xray(dict(context, uid=uid), candidate)

                self.assertTrue(valid)
                self.assertEqual(version, '26.11.9')
                self.assertEqual(json.loads(observed['kwargs']['input'])['log'], {
                    'access': 'none', 'error': 'none', 'loglevel': 'info',
                })
                self.assertEqual(observed['kwargs']['env'], self.ns['DEPLOY_PRIVILEGED_ENVIRONMENT'])
                self.assertNotIn('LD_PRELOAD', observed['kwargs']['env'])
                expected_environment = (target_environment if uid else {
                    **self.ns['DEPLOY_PRIVILEGED_ENVIRONMENT'],
                    'XRAY_LOCATION_ASSET': target_environment['XRAY_LOCATION_ASSET'],
                })
                self.assertEqual(observed['target_environment'], expected_environment)
                args = observed['args']
                self.assertEqual(args[0], '/usr/bin/nsenter' if separate_mount_namespace else '/usr/bin/setpriv')
                self.assertLess(args.index('/usr/bin/setpriv'), args.index(sys.executable))
                self.assertLess(args.index(sys.executable), args.index(context['executable']))
                self.assertIn('--reuid=' + str(uid), args)
                self.assertIn('--regid=5678', args)
                self.assertIn('--groups=5678,9012', args)
                self.assertIn('--no-new-privs', args)

    def test_validation_handoff_executes_xray_with_preserved_environment(self):
        target_environment = {'PATH': '/service/bin', 'XRAY_LOCATION_ASSET': '/srv/xray/assets'}
        with tempfile.TemporaryFile(mode='w+', encoding='utf-8') as environment:
            json.dump(target_environment, environment)
            environment.flush()
            environment.seek(0)
            inherited_fd = os.dup(environment.fileno())
            with patch.object(sys, 'argv', ['-c', str(inherited_fd), '/usr/local/bin/xray',
                                            'run', '-test']), \
                 patch.object(os, 'execve', side_effect=RuntimeError('exec intercepted')) as execve, \
                 self.assertRaisesRegex(RuntimeError, 'exec intercepted'):
                exec(self.ns['DEPLOY_EXEC_ENVIRONMENT'], {})
        execve.assert_called_once_with('/usr/local/bin/xray', ['/usr/local/bin/xray', 'run', '-test'],
                                       target_environment)

    def test_validation_projection_disables_every_log_destination(self):
        candidate = b'''{
          // Keep comments valid for unchanged, layout-only deployments.
          "log": {"access": "/tmp/access", "Error": "/tmp/error", "loglevel": "debug"},
          "LOG": {"Access": "/tmp/alias-access", "error": "/tmp/alias-error", "dnsLog": true},
          "outbounds": /* Only the logging destination should change. */ [
            {"protocol": "freedom", "tag": "https://example.test/*unchanged*/"}
          ]
        }'''
        projected = json.loads(self.ns['deploy_validation_data'](candidate))
        self.assertEqual(projected['log'], {
            'access': 'none', 'Error': 'none', 'loglevel': 'debug',
        })
        self.assertEqual(projected['LOG'], {
            'Access': 'none', 'error': 'none', 'dnsLog': True,
        })
        self.assertEqual(projected['outbounds'], [
            {'protocol': 'freedom', 'tag': 'https://example.test/*unchanged*/'},
        ])

    def test_validation_projection_adds_disabled_destinations_when_log_is_absent_or_null(self):
        projected = json.loads(self.ns['deploy_validation_data'](b'{"inbounds":[]}'))
        self.assertEqual(projected, {
            'inbounds': [], 'log': {'access': 'none', 'error': 'none'},
        })
        projected = json.loads(self.ns['deploy_validation_data'](b'{"log":null}'))
        self.assertEqual(projected, {'log': {'access': 'none', 'error': 'none'}})

    def test_validation_rejects_unsafe_log_shape_before_starting_xray(self):
        context = dict(pid=123, uid=0, gid=0, groups=[], executable='/usr/bin/xray', environment={})
        for candidate in (b'{"log":"/var/log/xray/error.log"}', b'{"log":{"access":42}}'):
            with self.subTest(candidate=candidate), patch.object(self.ns['subprocess'], 'run') as run:
                valid, lines, version = self.validate_with_xray(context, candidate)
                self.assertFalse(valid)
                self.assertIsNone(version)
                self.assertIn('valid log section', lines[0])
                run.assert_not_called()

    def test_corrupted_candidate_is_rejected_before_replacement(self):
        (self.plan_dir / 'candidate.json').write_bytes(b'corrupt')
        with self.assertRaises(self.ns['ActionError']) as error:
            self.apply()
        self.assertEqual(error.exception.code, 'CONFIG_PLAN')
        self.assertEqual(self.target.read_bytes(), self.original)

    def test_same_boot_start_guard_does_not_wait_for_the_apply_lock(self):
        self.apply()
        with patch.dict(self.ns, deploy_lock=lambda: self.fail('Normal restart must not reacquire the apply lock')):
            self.ns['recover_config'](self.identifier, before_start=True)

    def test_boot_guard_restores_file_without_starting_its_dependency(self):
        self.apply()
        journal_path = self.directory / 'deployment.json'
        journal = json.loads(journal_path.read_text(encoding='utf-8'))
        journal['phase'] = 'installed'
        journal_path.write_text(json.dumps(journal), encoding='utf-8')
        with patch.dict(self.ns, boot_id=lambda: 'next-boot', deploy_restart=lambda *args: self.fail('Boot guard must let systemd start Xray after it exits')):
            self.ns['recover_config'](self.identifier, before_start=True)
        self.assertEqual(self.target.read_bytes(), self.original)

    def test_crash_between_commit_marker_and_result_is_reported_as_success(self):
        self.apply()
        # The last progress checkpoint is still running; the durable commit
        # marker already records the successful health check.
        self.ns['recover_config'](self.identifier)
        result = json.loads((self.directory / 'state.json').read_text(encoding='utf-8'))
        self.assertEqual(result['state'], 'succeeded')
        self.assertEqual(self.target.read_bytes(), self.candidate)

    def test_recovery_reconstructs_receipt_if_worker_dies_before_progress_save(self):
        self.apply()
        journal_path = self.directory / 'deployment.json'
        journal = json.loads(journal_path.read_text(encoding='utf-8'))
        journal['phase'] = 'installed'
        journal_path.write_text(json.dumps(journal), encoding='utf-8')
        (self.directory / 'state.json').write_text(json.dumps(dict(self.state, configResult=None)), encoding='utf-8')
        self.ns['recover_config'](self.identifier)
        result = json.loads((self.directory / 'state.json').read_text(encoding='utf-8'))
        self.assertEqual(os.path.normpath(result['configResult']['backupPath']), os.path.normpath(str(self.directory / 'config.backup')))
        self.assertEqual(result['configResult']['rollback'], 'succeeded')

    def add_companion(self, existing=b'{"previous":"layout"}'):
        self.companion = self.target.with_name('config.wayrill.json')
        if existing is not None:
            self.companion.write_bytes(existing)
        data, stamp = self.ns['deploy_companion_read'](str(self.companion))
        self.companion_candidate = b'{"new":"layout"}'
        (self.plan_dir / 'candidate.wayrill.json').write_bytes(self.companion_candidate)
        self.plan.update(companionTarget=str(self.companion), companionSourceSha256=self.ns['deploy_optional_hash'](data),
                         companionSourceStamp=stamp, companionSha256=self.ns['deploy_digest'](self.companion_candidate))
        self.write_plan()
        return existing

    def test_success_installs_both_files_and_keeps_exact_backups(self):
        previous = self.add_companion()
        self.apply()
        self.assertEqual(self.companion.read_bytes(), self.companion_candidate)
        self.assertEqual((self.directory / 'wayrill.backup').read_bytes(), previous)
        self.assertEqual(self.state['configResult']['wayrillSha256'], self.plan['companionSha256'])

    def test_layout_only_save_keeps_config_inode_and_daemon(self):
        self.add_companion()
        self.plan['configSha256'] = self.plan['sourceSha256']
        (self.plan_dir / 'candidate.json').write_bytes(self.original)
        self.write_plan()
        inode = self.target.stat().st_ino
        with patch.dict(self.ns, deploy_restart=lambda *args: self.fail('Layout changes must not restart Xray')):
            self.apply()
        self.assertEqual(self.target.stat().st_ino, inode)
        self.assertEqual(self.target.read_bytes(), self.original)
        self.assertEqual(self.companion.read_bytes(), self.companion_candidate)

    def check_companion_rollback(self, previous):
        self.add_companion(previous)
        calls = []
        def restart(*args):
            calls.append(True)
            if len(calls) == 1:
                raise RuntimeError('failed restart')
        with patch.dict(self.ns, deploy_restart=restart), self.assertRaises(self.ns['ActionError']):
            self.apply()
        self.assertEqual(self.target.read_bytes(), self.original)
        self.assertEqual(self.companion.read_bytes() if self.companion.exists() else None, previous)

    def test_failed_restart_restores_existing_companion(self):
        self.check_companion_rollback(b'{"old":"layout"}')

    def test_failed_restart_removes_new_companion(self):
        self.check_companion_rollback(None)

    def test_companion_change_after_validation_is_preserved(self):
        self.add_companion()
        self.companion.write_bytes(b'{"external":true}')
        with self.assertRaises(self.ns['ActionError']) as error:
            self.apply()
        self.assertEqual(error.exception.code, 'CONFIG_CHANGED')
        self.assertEqual(self.target.read_bytes(), self.original)
        self.assertEqual(self.companion.read_bytes(), b'{"external":true}')

    def test_new_companion_appearing_after_validation_is_preserved(self):
        self.add_companion(None)
        self.companion.write_bytes(b'{"external":true}')
        with self.assertRaises(self.ns['ActionError']):
            self.apply()
        self.assertEqual(self.target.read_bytes(), self.original)
        self.assertEqual(self.companion.read_bytes(), b'{"external":true}')

    def test_crash_between_companion_and_xray_writes_restores_both(self):
        previous = self.add_companion()
        self.apply()
        # Simulate a kill after the first replace, before config.json or the
        # installed marker. Recovery must inspect bytes, not rely on the phase.
        self.target.write_bytes(self.original)
        journal_path = self.directory / 'deployment.json'
        journal = json.loads(journal_path.read_text(encoding='utf-8'))
        journal['phase'] = 'prepared'
        journal_path.write_text(json.dumps(journal), encoding='utf-8')
        with patch.dict(self.ns, deploy_restart=lambda *args: self.fail('The native config was never installed')):
            self.ns['recover_config'](self.identifier)
        self.assertEqual(self.target.read_bytes(), self.original)
        self.assertEqual(self.companion.read_bytes(), previous)

    def test_external_companion_edit_cannot_block_native_recovery(self):
        old = self.add_companion()
        starts = []
        def restart(*args):
            starts.append(self.target.read_bytes())
            if len(starts) == 1:
                self.companion.write_bytes(b'{"external":true}')
                raise RuntimeError('failed restart')
        with patch.dict(self.ns, deploy_restart=restart), self.assertRaises(self.ns['ActionError']) as failure:
            self.apply()
        self.assertEqual(starts, [self.candidate, self.original])
        self.assertEqual(failure.exception.code, 'CONFIG_RESTORED')
        self.assertIn('Wayrill file', failure.exception.message)
        self.assertEqual(self.companion.read_bytes(), b'{"external":true}')
        self.assertEqual(self.target.read_bytes(), self.original)
        self.assertEqual((self.directory / 'wayrill.backup').read_bytes(), old)

    def test_external_companion_conflict_survives_exhausted_restart_retries(self):
        self.add_companion()
        external = b'{"external":true}'
        def restart(service):
            if self.target.read_bytes() == self.candidate:
                self.companion.write_bytes(external)
            raise self.ns['ActionError']('CONFIG_RESTART', 'synthetic failure')

        with patch.dict(self.ns, deploy_restart=restart, RESTORE_RETRY_DELAYS=(0,)):
            with self.assertRaises(self.ns['ActionError']) as failure:
                self.apply()
            self.assertEqual(failure.exception.code, 'CONFIG_RESTART_PENDING')
            self.assertIn('Wayrill file', self.state['message'])
            self.ns['recover_config'](self.identifier, retry_restart=True)

        result = json.loads((self.directory / 'state.json').read_text(encoding='utf-8'))
        self.assertEqual(result['errorCode'], 'CONFIG_ROLLBACK')
        self.assertIn('Wayrill file', result['message'])
        self.assertIn('restarted', result['message'])
        self.assertEqual(self.target.read_bytes(), self.original)
        self.assertEqual(self.companion.read_bytes(), external)

    def test_merged_and_implicit_service_configs_are_rejected(self):
        for args in (['xray', 'run'], ['xray', '-c', 'a', '-c', 'b'], ['xray', '-confdir', '/etc/xray'], ['xray', '-c', 'stdin:']):
            with self.assertRaises(self.ns['ActionError']):
                self.ns['deploy_args'](args, '/etc/xray')
        self.assertEqual(self.ns['deploy_args'](['xray', 'run', '-config=/etc/config.json'], '/'), os.path.realpath('/etc/config.json'))


if __name__ == '__main__':
    unittest.main()
