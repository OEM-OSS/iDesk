import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/models/cm_file_model.dart';
import 'package:idesk/models/file_model.dart';

void main() {
  const progress = {'id': 7, 'totalSize': 10, 'finishedSize': 10};

  test('CM waits for Done at full byte count and keeps a publication error', () {
    final job = CmFileLog();
    void send(Map<String, dynamic> row) => job.updateTransfer(
        TransferJobSerdeData.fromJson({...progress, ...row}),
        calcSpeed: false);

    send({'finishedSize': 5});
    expect(job.state, JobState.inProgress);
    send({});
    expect(job.finishedSize, job.totalSize);
    expect(job.state, JobState.inProgress);
    send({'error': 'rename failed'});
    send({'finishedSize': 5});
    send({'done': true});
    expect(job.state, JobState.error);
    expect(job.err, 'rename failed');
    expect(job.finishedSize, 10);
  });

  for (final size in [0, 10]) {
    test('CM requires explicit completion for $size bytes', () {
      final job = CmFileLog();
      final row = {'id': 7, 'totalSize': size, 'finishedSize': size};
      job.updateTransfer(TransferJobSerdeData.fromJson(row), calcSpeed: false);
      expect(job.state, isNot(JobState.done));
      job.updateTransfer(TransferJobSerdeData.fromJson({...row, 'done': true}),
          calcSpeed: false);
      job.updateTransfer(TransferJobSerdeData.fromJson(progress),
          calcSpeed: false);
      expect(job.state, JobState.done);
      expect(job.err, isEmpty);
      expect(job.totalSize, size);
    });
  }

  test('CM keeps skip and cancel distinct from success after late progress', () {
    for (final result in [{'cancel': true}, {'error': 'skipped'}]) {
      final job = CmFileLog();
      job.updateTransfer(TransferJobSerdeData.fromJson({...progress, ...result}),
          calcSpeed: false);
      job.updateTransfer(TransferJobSerdeData.fromJson(progress),
          calcSpeed: false);
      expect(job.state, JobState.done);
      expect(job.err, 'skipped');
    }
  });
}
