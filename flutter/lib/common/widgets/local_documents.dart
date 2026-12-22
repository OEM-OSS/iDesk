import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:idesk/common.dart';
import 'package:idesk/consts.dart';
import 'package:idesk/models/platform_model.dart';

enum IDeskDocument {
  server('ID/Relay Server'),
  mac('macOS'),
  linux('Wayland'),
  privacy('Privacy Statement'),
  license('GNU AGPL v3');

  const IDeskDocument(this.title);
  final String title;

  Future<String> _read(bool chinese) async {
    switch (this) {
      case IDeskDocument.license:
        return rootBundle.loadString('assets/AGPL-3.0.txt');
      case IDeskDocument.privacy:
        return rootBundle.loadString(
            chinese ? 'assets/privacy_zh.txt' : 'assets/privacy_en.txt');
      case IDeskDocument.server:
        return chinese
            ? '在“设置”中打开“ID/中继服务器”。按管理员提供的信息填写 ID 服务器、中继服务器、API 地址和服务器公钥。请使用 HTTPS 访问 API，并在保存前核对公钥。切勿填写服务器私钥。\n\n'
                '通过 ID 连接时，两台设备需要使用同一个 ID 服务。如果设置已锁定，请联系管理员。'
            : 'In Settings, open ID/Relay Server. Enter the ID server, relay '
                'server, API address and server public key supplied by your '
                'administrator. Use HTTPS for the API and confirm the public '
                'key before saving. Never enter a server private key.\n\n'
                'Both devices need the same ID service to connect by ID. '
                'If the settings are locked, contact your administrator.';
      case IDeskDocument.mac:
        return chinese
            ? '在 iDesk 首页点击“配置”，在系统设置的“隐私与安全性”中查看 iDesk 的权限。\n\n'
                '屏幕录制允许对方查看屏幕，辅助功能允许远程控制，输入监控允许 iDesk 接收键盘输入。仅授予需要的权限。如果系统提示，请重新打开 iDesk。'
            : 'Select Configure on the iDesk home screen. In System Settings, '
                'open Privacy & Security and review the permissions for iDesk.\n\n'
                'Screen Recording lets a remote user see the display. '
                'Accessibility allows remote control. Input Monitoring lets '
                'iDesk receive keyboard input. Grant only the permissions you '
                'need and reopen iDesk if macOS asks you to.';
      case IDeskDocument.linux:
        return chinese
            ? '在 Wayland 下，远程设备上的其他程序可能读取您输入的内容，包括密码。请仅在信任的设备上启用键盘输入。\n\n'
                '屏幕共享取决于桌面会话。若 iDesk 提供 DRM 屏幕捕获，请先阅读提示。无人值守访问不可用时，可尝试 X11 会话。如果登录界面仍不可用，请让管理员检查登录管理器是否使用 Wayland。'
            : 'On Wayland, other programs on the remote device may read '
                'keystrokes, including passwords. Enable keyboard input only '
                'on a device you trust.\n\n'
                'Screen sharing depends on the desktop session. Review the '
                'prompt before enabling DRM capture. If unattended access '
                'is unavailable, try an X11 session. If the login screen '
                'is still unavailable, ask your administrator to check '
                'whether the display manager uses Wayland.';
    }
  }

  void show({OverlayDialogManager? dialogManager}) {
    final saved = bind.mainGetLocalOption(key: kCommConfKeyLang);
    final language = saved.isEmpty ? localeName.toString() : saved;
    final chinese = language.toLowerCase().startsWith('zh');
    final text = _read(chinese);
    (dialogManager ?? gFFI.dialogManager).show((setState, close, context) {
      return CustomAlertDialog(
        title: Text(translate(title)),
        content: FutureBuilder<String>(
          future: text,
          builder: (context, snapshot) {
            if (snapshot.hasError) {
              return Text(chinese ? '无法读取本地文档。' : 'Cannot read this document.');
            }
            if (!snapshot.hasData) return const LinearProgressIndicator();
            return SelectableText(snapshot.data!,
                style: const TextStyle(height: 1.5));
          },
        ),
        actions: [dialogButton('Close', onPressed: close)],
        onCancel: close,
      );
    }, backDismiss: true, clickMaskDismiss: true);
  }
}
