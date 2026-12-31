import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/desktop/pages/file_manager_page.dart' as desktop;
import 'package:idesk/mobile/pages/file_manager_page.dart' as mobile;
import 'package:idesk/models/file_model.dart';

void main() {
  const detail = 'Failed to read 1 file: folder/locked.txt';

  test('a later successful transfer cannot mask a failed folder', () {
    final failed = JobProgress()..state = JobState.error;
    final next = JobProgress()..state = JobState.inProgress;
    expect(mobile.transferSheetJob([failed, next]), same(next));
    next.state = JobState.done;
    expect(mobile.transferSheetJob([failed, next]), same(failed));
  });

  testWidgets('desktop tooltip adds the detail only to errors', (tester) async {
    final job = JobProgress()
      ..state = JobState.error
      ..err = detail;
    Future<void> show(String status) => tester.pumpWidget(MaterialApp(
        home: Scaffold(body: desktop.transferStatusTooltip(job, status))));

    await show('Failed');
    expect(find.text('Failed'), findsOneWidget);
    expect(find.byTooltip('Failed\n$detail'), findsOneWidget);
    job.err = '';
    await show('Failed');
    expect(find.byTooltip('Failed'), findsOneWidget);
    job.state = JobState.done;
    job.err = 'skipped';
    await show('Skipped');
    expect(find.byTooltip('Skipped'), findsOneWidget);
  });

  testWidgets('mobile error sheet displays the job error and can be dismissed',
      (tester) async {
    final job = JobProgress()
      ..state = JobState.error
      ..err = detail;
    var dismissed = false;
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        bottomSheet: Builder(
          builder: (context) => mobile.BottomSheetBody.transferError(context, job,
              title: 'Error!', onCanceled: () => dismissed = true),
        ),
      ),
    ));
    expect(find.byIcon(Icons.error), findsOneWidget);
    expect(find.text(detail), findsOneWidget);
    await tester.tap(find.byIcon(Icons.info_outline));
    await tester.pumpAndSettle();
    expect(tester.widget<SelectableText>(find.byType(SelectableText)).data, detail);
    await tester.tap(find.byType(TextButton));
    await tester.pumpAndSettle();
    await tester.tap(find.byIcon(Icons.cancel_outlined));
    expect(dismissed, isTrue);
  });
}
