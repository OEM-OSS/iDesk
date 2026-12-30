import 'dart:async';
import 'dart:convert';

import 'package:idesk/common.dart' show OverlayDialogManager;
import 'package:idesk/generated_bridge.dart';
import 'package:idesk/models/file_model.dart';
import 'package:idesk/models/model.dart';
import 'package:idesk/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:uuid/uuid.dart';

final _sessionId = UuidValue('00000000-0000-0000-0000-000000000000');

class _FakeFFI implements FFI {
  @override
  String id = 'test-peer';
  @override
  UuidValue get sessionId => _sessionId;
  @override
  late final FfiModel ffiModel = FfiModel(WeakReference(this));

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

FileController _createController(FileFetcher fileFetcher, {bool isLocal = false}) {
  final ffi = _FakeFFI();
  return FileController(
    isLocal: isLocal,
    getSessionID: () => _sessionId,
    rootState: WeakReference(ffi),
    jobController: JobController(() => _sessionId, () => null),
    fileFetcher: fileFetcher,
    getOtherSideDirectoryData: () =>
        DirectoryData(FileDirectory(), DirectoryOptions()),
  );
}

FileDirectory _directory(String path) => FileDirectory()..path = path;

String _directoryJson(String path) => jsonEncode({
      'id': 0,
      'path': path,
      'entries': <Object>[],
    });

class _SentRead {
  final String path;
  final bool includeHidden;

  const _SentRead(this.path, this.includeHidden);
}

class _FileBinding extends Fake implements IDeskImpl {
  int _jobId = 0;
  final emptyDirsDispatch = Completer<void>();
  final cancelled = <int>[];

  @override
  Future<void> sessionSendFiles(
      {required UuidValue sessionId,
      required int actId,
      required String path,
      required String to,
      required int fileNum,
      required bool includeHidden,
      required bool isRemote,
      required bool isDir,
      dynamic hint}) async {}

  @override
  Future<void> sessionReadRemoteEmptyDirsRecursiveSync(
          {required UuidValue sessionId,
          required String path,
          required bool includeHidden,
          dynamic hint}) =>
      emptyDirsDispatch.future;

  @override
  Future<void> sessionCancelJob(
      {required UuidValue sessionId, required int actId, dynamic hint}) async {
    cancelled.add(actId);
  }

  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      name;

  @override
  String mainGetCommonSync({required String key, dynamic hint}) =>
      '${++_jobId}';
}

class _DirectoryFetcher extends FileFetcher {
  _DirectoryFetcher() : super(() => _sessionId);

  final scans = <String>[];

  @override
  Future<List<FileDirectory>> readEmptyDirs(
      String path, bool isLocal, bool showHidden) async {
    scans.add(path);
    if (path == '/invalid') throw const FormatException('invalid path');
    if (path == '/slow') throw TimeoutException('slow scan');
    if (path == '/changed') throw StateError('session changed');
    return [];
  }

  @override
  Future<FileDirectory> fetchDirectoryRecursiveToRemove(
          int actID, String path, bool isLocal, bool showHidden) async =>
      _directory(path)..entries = [Entry()..name = 'a', Entry()..name = 'b'];
}

class _DeletingController extends FileController {
  final confirmations = <String>[];
  final cleanups = <int>[];
  final String firstResult;

  _DeletingController({this.firstResult = 'done'})
      : super(
          isLocal: false,
          getSessionID: () => _sessionId,
          rootState: WeakReference(_FakeFFI()),
          jobController: JobController(() => _sessionId, () => null),
          fileFetcher: _DirectoryFetcher(),
          getOtherSideDirectoryData: () =>
              DirectoryData(FileDirectory(), DirectoryOptions()),
        );

  @override
  OverlayDialogManager? get dialogManager => null;

  @override
  Future<bool?> showRemoveDialog(
      String title, String content, bool showCheckbox) async {
    confirmations.add(content);
    return firstResult != 'cancel' || confirmations.length > 1;
  }

  @override
  Future<void> sendRemoveEmptyDir(String path, int fileNum, int actId) async {
    cleanups.add(fileNum);
  }

  @override
  void sendRemoveFile(String path, int fileNum, int actId) {
    scheduleMicrotask(() {
      if (fileNum == 0 && firstResult == 'timeout') return;
      if (fileNum == 0 && firstResult == 'failed') {
        jobController.jobError({'id': '$actId', 'file_num': '0', 'err': 'failed'});
        return;
      }
      selectedItems.reconcile(
          selectedItems.items.where((entry) => entry.path != path).toList());
      unawaited(
          jobController.jobDone({'id': '$actId', 'file_num': '$fileNum'}));
    });
  }

  @override
  Future<bool> refresh() async => true;
}

void main() {
  test('transfer errors only count known files and keep initial progress', () {
    platformFFI.setBindingForTesting(_FileBinding());
    for (final number in ['1', '-1', '5', null]) {
      final controller = JobController(() => _sessionId, () => null);
      final job = JobProgress()
        ..id = 7
        ..type = JobType.transfer
        ..state = JobState.inProgress
        ..recvJobRes = true
        ..fileCount = 5
        ..fileNum = -1;
      controller.jobTable.add(job);
      expect(job.getStatus(), contains('0/5 files'));
      controller.jobError({'id': '7', 'file_num': number, 'err': 'write failed'});
      controller.jobError({'id': '7', 'file_num': '2', 'err': 'late failure'});
      expect(job.getStatus(),
          number == '1' ? contains('2/5 files') : isNot(contains(' files')));
      expect(job.state, JobState.error);
      expect(job.err, 'write failed');
      expect(job.fileNum, int.tryParse(number ?? '') ?? -1);
    }
  });

  test('conflict cancellation keeps queued siblings at zero and errors intact',
      () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final controller = JobController(() => _sessionId, () => null);
    final first = controller.addTransferJob(Entry(), false);
    final queued = controller.addTransferJob(Entry(), false);
    final failed = controller.addTransferJob(Entry(), false);
    controller.registerTransferConflictBatch([first, queued, failed]);
    for (final job in controller.jobTable) {
      job.fileCount = 4;
    }
    controller.jobError({'id': '$failed', 'file_num': '2', 'err': 'failed'});
    await controller.cancelTransferConflictBatch(first);
    await controller.cancelTransferConflictBatch(failed);
    for (final job in controller.jobTable.take(2)) {
      expect(job.err, 'cancel');
      expect(job.getStatus(), contains('0/4 files'));
    }
    expect(controller.jobTable.last.state, JobState.error);
    expect(controller.jobTable.last.err, 'failed');
  });

  for (final download in [false, true]) {
    final direction = download ? 'download' : 'upload';
    for (final result in ['failed', 'done', 'skipped', 'cancel']) {
      test('$direction keeps $result after late progress and completion',
          () async {
        platformFFI.setBindingForTesting(_FileBinding());
        final files = _DeletingController();
        final controller = files.jobController;
        final id = controller.addTransferJob(Entry()..size = 10, download);
        final job = controller.jobTable.single..fileCount = 4;
        controller.registerTransferConflictBatch([id]);
        final progress = {
          'id': '$id',
          'file_num': '1',
          'speed': '3.5',
          'finished_size': '6',
        };
        controller.tryUpdateJobProgress(progress);
        if (result == 'done') {
          await controller.jobDone({'id': '$id', 'file_num': '1'});
        } else if (result == 'cancel') {
          await controller.cancelTransferConflictBatch(id);
        } else {
          controller.jobError({...progress, 'err': result});
        }

        final lateUpdate = {
          'id': '$id',
          'file_num': '3',
          'speed': '8',
          'finished_size': '9',
        };
        controller.tryUpdateJobProgress(lateUpdate);
        expect(await controller.jobDone({'id': '$id', 'file_num': '3'}), isFalse);
        controller.jobError({...lateUpdate, 'err': 'skipped'});
        controller.updateFolderFiles({
          'info': jsonEncode({'id': id, 'num_entries': 7, 'total_size': 90.0}),
        });
        files.initDirAndHome({
          'value': jsonEncode({'id': id, 'path': '/late', 'entries': []}),
        });

        final completed = result == 'done' || result == 'skipped';
        expect(job.getStatus(), contains(completed ? '4/4 files' : '2/4 files'));
        expect(job.fileCount, 4);
        expect(job.totalSize, 10);
        expect(job.state, result == 'failed' ? JobState.error : JobState.done);
        expect(job.err, result == 'done' ? '' : result);
        expect(job.fileNum, 1);
        expect(job.speed, 3.5);
        expect(job.finishedSize, completed ? 10 : 6);
        expect(controller.hasTransferConflictJob(id), isFalse);
      });
    }
  }

  test('download completion still allows an empty directory validation error',
      () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final controller = JobController(() => _sessionId, () => null);
    final id = controller.addTransferJob(Entry()..entryType = 0, true);
    final job = controller.jobTable.single;
    final done = {'id': '$id', 'file_num': '1'};
    expect(await controller.jobDone(done), isTrue);
    controller.jobError({'id': '$id', 'file_num': '-1', 'err': 'invalid path'});
    expect(await controller.jobDone(done), isFalse);
    expect(job.state, JobState.error);
    expect(job.err, 'invalid path');
    expect(job.fileNum, -1);
    expect(job.getStatus(), isNot(contains(' files')));
  });

  test('transfer completion cannot acknowledge a directory deletion', () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final controller = JobController(() => _sessionId, () => null);
    final upload = controller.addTransferJob(Entry(), false);
    final dir = controller.addDeleteDirJob(Entry()..entryType = 0, true, 2);
    final deletion = controller.jobResultListener.start(dir, 0);
    final done = {'id': '$upload', 'file_num': '1'};
    expect(await controller.jobDone(done), isTrue);
    expect(await controller.jobDone(done), isFalse);
    expect(controller.jobResultListener.isListening, isTrue);
    final first = {'id': '$dir', 'file_num': '0'};
    expect(await controller.jobDone(first), isFalse);
    expect(await deletion, first);
    final second = controller.jobResultListener.start(dir, 1);
    await controller.jobDone(first);
    expect(controller.jobResultListener.isListening, isTrue);
    final last = {'id': '$dir', 'file_num': '1'};
    expect(await controller.jobDone(last), isTrue);
    expect(await second, last);
  });

  test('deletion replies still match the request after clearing the job list',
      () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final controller = JobController(() => _sessionId, () => null);
    final old = controller.addDeleteDirJob(Entry(), true, 1);
    final id = controller.addDeleteFileJob(Entry(), true);
    final deletion = controller.jobResultListener.start(id, 0);
    controller.jobTable.clear();
    await controller.jobDone({'id': '$old', 'file_num': '0'});
    controller.jobError({'id': '$old', 'file_num': '0', 'err': 'late'});
    expect(controller.jobResultListener.isListening, isTrue);
    final reply = {'id': '$id', 'file_num': '0'};
    await controller.jobDone(reply);
    expect(await deletion, reply);
  });

  for (final result in ['done', 'failed', 'cancel', 'timeout']) {
    testWidgets('directory cleanup after $result then success', (tester) async {
      platformFFI.setBindingForTesting(_FileBinding());
      final files = _DeletingController(firstResult: result);
      files.selectedItems.add(Entry()
        ..name = 'dir'
        ..path = '/dir'
        ..entryType = 0);
      final deletion = files.removeAction(files.selectedItems);
      await tester.pump();
      if (result == 'timeout') await tester.pump(const Duration(seconds: 5));
      await deletion;
      expect(files.confirmations, hasLength(2));
      expect(files.cleanups, result == 'done' ? [1] : isEmpty);
      final job = files.jobController.jobTable.single;
      expect(job.state, result == 'done' ? JobState.done : JobState.error);
      if (result != 'done') expect(job.err, isNotEmpty);
    });
  }

  test('late deletion errors match the file, request errors match the job',
      () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final controller = JobController(() => _sessionId, () => null);
    final id = controller.addDeleteDirJob(Entry(), true, 2);
    final second = controller.jobResultListener.start(id, 1);
    controller.jobError({'id': '$id', 'file_num': '0', 'err': 'late failure'});
    expect(controller.jobResultListener.isListening, isTrue);
    final done = {'id': '$id', 'file_num': '1'};
    expect(await controller.jobDone(done), isFalse);
    expect(await second, done);
    expect(controller.jobTable.single.err, 'late failure');
    expect(controller.jobTable.single.state, JobState.error);
    for (final number in ['0', '-1', null]) {
      final reply = controller.jobResultListener.start(id, 1);
      final error = {
        'id': '$id',
        'file_num': number,
        'err': number == '0' ? 'one-way-file-transfer-tip' : 'failed',
      };
      controller.jobError(error);
      expect(await reply, error);
    }
  });

  testWidgets('ordinary remote empty-directory reads wait 30 seconds',
      (tester) async {
    final fetcher = FileFetcher(() => _sessionId);
    final read = expectLater(fetcher.registerReadEmptyDirsTask(false, '/slow'),
        throwsA('Failed to read empty dirs, timeout'));
    await tester.pump(const Duration(seconds: 29));
    expect(fetcher.remoteEmptyDirsTasks, contains('/slow'));
    await tester.pump(const Duration(seconds: 1));
    await read;
    expect(fetcher.remoteEmptyDirsTasks, isEmpty);
  });

  for (final local in [true, false]) {
    test('empty-directory scan failures stay within one job (local=$local)',
        () async {
      final binding = _FileBinding();
      platformFFI.setBindingForTesting(binding);
      final fetcher = _DirectoryFetcher();
      final files = _createController(fetcher, isLocal: local);
      files.rootState.target!.ffiModel.pi.version = '1.5.5';
      for (final name in ['invalid', 'slow', 'changed', 'valid']) {
        files.selectedItems.add(Entry()
          ..name = name
          ..path = '/$name'
          ..entryType = 0);
      }
      await files.sendFiles(files.selectedItems,
          DirectoryData(_directory('/target'), DirectoryOptions()));
      expect(fetcher.scans, ['/invalid', '/slow', '/changed', '/valid']);
      final jobs = files.jobController.jobTable;
      expect(binding.cancelled, jobs.take(3).map((job) => job.id));
      for (final job in jobs.take(3)) {
        expect(job.state, JobState.error);
        expect(job.fileNum, -1);
        expect(job.err, isNotEmpty);
      }
      expect(jobs.first.err, 'invalid path');
      expect(jobs.last.state, JobState.inProgress);
    });
  }

  for (final scenario in ['completion', 'reconnect', 'dispatch reconnect']) {
    testWidgets('SAF retry after $scenario', (tester) async {
      const path = '/@idesk/tree/grant/root';
      final response = jsonEncode({
        'path': path,
        'empty_dirs': [jsonDecode(_directoryJson('$path/empty'))],
      });
      final binding = _FileBinding();
      platformFFI.setBindingForTesting(binding);
      final fetcher = FileFetcher(() => _sessionId);
      final first = expectLater(
          fetcher.readEmptyDirs(path, false, false),
          scenario == 'completion'
              ? completion(isNotEmpty)
              : throwsA(isA<StateError>()));
      try {
        if (scenario != 'dispatch reconnect')
          binding.emptyDirsDispatch.complete();
        await tester.pump(const Duration(seconds: 3));
        if (scenario != 'completion') {
          fetcher.beginRemoteSession();
        } else {
          fetcher.tryCompleteEmptyDirsTask(response, 'false');
        }
        if (scenario == 'dispatch reconnect')
          binding.emptyDirsDispatch.complete();
        await tester.pump();
        final retry = expectLater(
            fetcher.readEmptyDirs(path, false, false).then((directories) =>
                directories.map((directory) => directory.path)),
            completion(['$path/empty']));
        await tester.pump();
        await tester.pump(const Duration(seconds: 28));
        fetcher.tryCompleteEmptyDirsTask(response, 'false');
        await tester.pump(const Duration(seconds: 2));
        await retry;
      } finally {
        await tester.pump(const Duration(seconds: 30));
      }
      await first;
    });
  }

  test('deletion confirms all five files despite refreshed selection',
      () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final controller = _DeletingController();
    final files = ['a.txt', 'b.txt', 'c.txt', 'd.txt', 'e.txt']
        .map((name) => Entry()
          ..name = name
          ..path = '/selected/$name')
        .toList();
    controller.selectedItems.selectAll(files);

    await controller.removeAction(controller.selectedItems);

    expect(controller.confirmations, files.map((file) => file.path));
    expect(controller.selectedItems.items, isEmpty);
  });

  test('the Windows drive list keeps its drives under every sort', () {
    for (final sort in SortBy.values) {
      final directory = FileDirectory()
        ..entries = ['C:', 'D:']
            .map((name) => Entry()
              ..name = name
              ..entryType = 3)
            .toList();
      directory.changeSortStyle(sort);
      expect(directory.entries.map((entry) => entry.name),
          unorderedEquals(['C:', 'D:']),
          reason: '$sort');
    }
  });

  test('a fast remote response is matched after registration', () async {
    late final FileFetcher fileFetcher;
    fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, __) {
        fileFetcher.tryCompleteTask(_directoryJson(path), 'false');
        return Future<void>.value();
      },
    );
    final directory = await fileFetcher.fetchDirectory('/fast', false, false);
    expect(directory.path, '/fast');
  });

  test('a resolved Home path completes the sole empty-path request', () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final controller = _createController(fileFetcher);
    controller.directory.value = _directory('/initial');

    final home = controller.openDirectory('');
    await Future<void>.delayed(Duration.zero);
    final response = _directoryJson('/home/user');
    controller.initDirAndHome({'value': response});
    expect(controller.homePath, '/home/user');
    expect(controller.directory.value.path, '/initial');
    fileFetcher.tryCompleteTask(response, 'false');
    expect(await home, isTrue);
    expect(controller.directory.value.path, '/home/user');
    expect(sent.single.path, isEmpty);
  });

  test('an automatic response initializes Home without a pending request', () {
    final controller = _createController(FileFetcher(() => _sessionId));

    controller.initDirAndHome({'value': _directoryJson('/home/user')});

    expect(controller.homePath, '/home/user');
    expect(controller.directory.value.path, '/home/user');
  });

  test('a read error completes the sole pending request', () async {
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) async {},
    );
    final request = fileFetcher.fetchDirectory('/denied', false, false);
    await Future<void>.delayed(Duration.zero);
    final expectation = expectLater(request, throwsA('permission denied'));

    fileFetcher.tryCompleteRemoteTaskWithError('permission denied');

    await expectation;
    expect(fileFetcher.hasPendingRemoteRead('/denied'), isFalse);
  });

  test('same-path requests share the pending read', () async {
    final sent = <_SentRead>[];
    late final FileFetcher fileFetcher;
    fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final controller = _createController(fileFetcher);
    controller.directory.value = _directory('/initial');

    final first = controller.openDirectory('/same');
    final waiting = controller.openDirectory('/same');

    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.path), ['/same']);
    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect(await first, isTrue);
    await Future<void>.delayed(Duration.zero);

    expect(sent.map((request) => request.path), ['/same']);
    expect(await waiting, isTrue);
    expect(controller.directory.value.path, '/same');
  });

  test('same-path requests with different hidden options are serialized',
      () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );

    final first = fileFetcher.fetchDirectory('/same', false, false);
    final second = fileFetcher.fetchDirectory('/same', false, true);

    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false]);

    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await first).path, '/same');
    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false, true]);

    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await second).path, '/same');
  });

  test('session invalidation cancels active and waiting reads', () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final first = fileFetcher.fetchDirectory('/same', false, false);
    final waiting = fileFetcher.fetchDirectory('/same', false, true);
    await Future<void>.delayed(Duration.zero);
    final firstError = expectLater(first, throwsA(isA<StateError>()));
    final waitingError = expectLater(waiting, throwsA(isA<StateError>()));

    fileFetcher.beginRemoteSession();

    await firstError;
    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false]);
    await waitingError;
    expect(fileFetcher.hasPendingRemoteRead('/same'), isFalse);
    final replacement = fileFetcher.fetchDirectory('/same', false, true);
    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false, true]);
    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await replacement).path, '/same');
  });

  test('navigation ignores stale directory responses', () async {
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) async {},
    );
    final controller = _createController(fileFetcher);
    controller.directory.value = _directory('/initial');

    final stale = controller.openDirectory('/stale');
    final latest = controller.openDirectory('/latest');
    await Future<void>.delayed(Duration.zero);

    fileFetcher.tryCompleteTask(_directoryJson('/latest'), 'false');
    expect(await latest, isTrue);
    fileFetcher.tryCompleteTask(_directoryJson('/stale'), 'false');
    expect(await stale, isTrue);

    expect(controller.directory.value.path, '/latest');
  });
}
