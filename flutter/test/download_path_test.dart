import 'dart:io';

import 'package:idesk/generated_bridge.dart';
import 'package:idesk/models/file_model.dart';
import 'package:idesk/models/model.dart';
import 'package:idesk/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:uuid/uuid.dart';

final _sessionId = UuidValue('00000000-0000-4000-8000-000000000001');

class _Binding extends Fake implements IDeskImpl {
  final sent = <String>[];
  final created = <String>[];
  final cancelled = <int>[];
  final includeHiddenRequests = <bool>[];
  int nextId = 0;

  @override
  String mainGetCommonSync({required String key, dynamic hint}) =>
      '${++nextId}';

  @override
  int versionToNumber({required String v, dynamic hint}) =>
      v == '1.3.3' ? 1 : 2;

  @override
  Future<void> sessionSendFiles({
    required UuidValue sessionId,
    required int actId,
    required String path,
    required String to,
    required int fileNum,
    required bool includeHidden,
    required bool isRemote,
    required bool isDir,
    dynamic hint,
  }) async {
    expect(isRemote, isTrue);
    includeHiddenRequests.add(includeHidden);
    sent.add(to);
  }

  @override
  Future<void> sessionCreateDir({
    required UuidValue sessionId,
    required int actId,
    required String path,
    required bool isRemote,
    dynamic hint,
  }) async {
    expect(isRemote, isFalse);
    created.add(path);
  }

  @override
  Future<void> sessionCancelJob({
    required UuidValue sessionId,
    required int actId,
    dynamic hint,
  }) async {
    cancelled.add(actId);
  }
}

class _Session extends Fake implements FFI {
  @override
  final String id = 'download-test';
  @override
  UuidValue get sessionId => _sessionId;
  @override
  late final ffiModel = FfiModel(WeakReference(this));
}

class _Fetcher extends FileFetcher {
  _Fetcher() : super(() => _sessionId);
  List<String> emptyDirectories = [];
  final includeHiddenScans = <bool>[];

  @override
  Future<List<FileDirectory>> readEmptyDirs(
      String path, bool isLocal, bool showHidden) async {
    includeHiddenScans.add(showHidden);
    return emptyDirectories.map((path) => FileDirectory()..path = path).toList();
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Binding binding;
  late _Session session;
  late _Fetcher fetcher;
  late FileController controller;
  late DirectoryData destination;

  setUp(() {
    binding = _Binding();
    platformFFI.setBindingForTesting(binding);
    session = _Session();
    session.ffiModel.pi.version = '1.5.1';
    fetcher = _Fetcher();
    destination =
        DirectoryData(FileDirectory()..path = '/downloads', DirectoryOptions());
    controller = FileController(
      isLocal: false,
      getSessionID: () => _sessionId,
      rootState: WeakReference(session),
      jobController: JobController(() => _sessionId, () => null),
      fileFetcher: fetcher,
      getOtherSideDirectoryData: () => destination,
    );
    controller.directory.value.path = '/remote';
  });

  tearDown(() => session.ffiModel.dispose());

  Future<void> download(String name, {bool directory = false}) async {
    final entry = Entry()
      ..name = name
      ..path = '/remote/$name'
      ..entryType = directory ? 0 : 4;
    final items = SelectedItems(isLocal: false)..add(entry);
    await controller.sendFiles(items, destination);
  }

  test('advertised skip support includes hidden files and empty directories',
      () async {
    session.ffiModel.pi.version = '1.5.7';
    session.ffiModel.pi.setFileTransferCapabilities('{"skip_unreadable":true}');
    fetcher.emptyDirectories = ['/remote/docs/.empty'];
    await download('docs', directory: true);
    expect(binding.includeHiddenRequests, [true]);
    expect(fetcher.includeHiddenScans, [true]);
    expect(binding.created, ['/downloads/docs/.empty']);
    expect(binding.cancelled, isEmpty);
  });

  test('same-version legacy peers keep the existing hidden file setting',
      () async {
    session.ffiModel.pi.version = '1.5.7';
    await download('first', directory: true);
    session.ffiModel.pi.setFileTransferCapabilities('{"skip_unreadable":"true"}');
    await download('second', directory: true);
    destination.options.showHidden = true;
    await download('third', directory: true);
    expect(binding.includeHiddenRequests, [false, false, true]);
    expect(fetcher.includeHiddenScans, [false, false, true]);
  });

  test('a reconnect clears stale skip support without importing display flags',
      () {
    final peer = session.ffiModel.pi;
    for (final next in [null, '', '{', '[]', '{}', '{"skip_unreadable":false}']) {
      peer.setFileTransferCapabilities(
          '{"skip_unreadable":true,"is_wayland":true}');
      expect(peer.canSkipUnreadable, isTrue);
      expect(peer.platformAdditions, isEmpty);
      peer.setFileTransferCapabilities(next);
      expect(peer.canSkipUnreadable, isFalse);
    }
  });

  test('downloads refuse peer listing names that escape the local folder',
      () async {
    await download('report.txt');
    expect(binding.sent, ['/downloads/report.txt']);
    binding.sent.clear();
    for (final windows in [false, true]) {
      destination.options.isWindows = windows;
      destination.directory.path = windows ? r'C:\downloads' : '/downloads';
      for (final name in [
        '../outside.txt',
        '/outside.txt',
        '.',
        '..',
        '',
        'bad\x00name',
        if (windows) ...[r'..\outside.txt', r'C:\outside.txt', r'\\host\share'],
      ]) {
        await download(name);
        expect(binding.sent, isEmpty, reason: name);
        expect(controller.jobController.jobTable.last.state, JobState.error);
      }
    }
    await controller.jobController.jobDone({
      'id': '${controller.jobController.jobTable.last.id}',
      'file_num': '0',
    });
    expect(controller.jobController.jobTable.last.state, JobState.error);
  });

  test('empty-directory downloads reject paths outside the selected folder',
      () async {
    for (final path in ['/remote/other/empty', '/remote/docs/../out']) {
      fetcher.emptyDirectories = ['/remote/docs/ok', path];
      await download('docs', directory: true);
      expect(binding.created, isEmpty, reason: path);
      expect(controller.jobController.jobTable.last.state, JobState.error);
    }
    fetcher.emptyDirectories = ['/remote/docs', '/remote/docs/sub/empty'];
    await download('docs', directory: true);
    expect(binding.created, ['/downloads/docs', '/downloads/docs/sub/empty']);
  });

  test('empty-directory downloads refuse existing local links', () async {
    final temporary =
        await Directory.systemTemp.createTemp('idesk_download_');
    addTearDown(() => temporary.delete(recursive: true));
    final outside = await Directory('${temporary.path}/outside').create();
    final downloads = await Directory('${temporary.path}/downloads').create();
    await Link('${downloads.path}/docs').create(outside.path);
    destination.directory.path = downloads.path;
    destination.options.isWindows = Platform.isWindows;
    session.ffiModel.pi.setFileTransferCapabilities('{"skip_unreadable":true}');
    fetcher.emptyDirectories = ['/remote/docs/empty'];
    await download('docs', directory: true);
    expect(binding.created, isEmpty);
    expect(binding.cancelled, [controller.jobController.jobTable.last.id]);
    expect(controller.jobController.jobTable.last.state, JobState.error);
  });
}
