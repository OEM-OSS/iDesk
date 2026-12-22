#include "privacy_notice.h"
#include "../resources/resource.h"

#include <algorithm>

namespace {
void DrawLine(HDC dc, const RECT& area, const wchar_t* text, const wchar_t* family,
              int size, int weight, COLORREF color)
{
    HFONT font = CreateFontW(-size, 0, 0, 0, weight, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                             OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY,
                             DEFAULT_PITCH | FF_DONTCARE, family);
    HGDIOBJ previous = font ? SelectObject(dc, font) : nullptr;
    SetTextColor(dc, color);
    RECT bounds = area;
    DrawTextW(dc, text, -1, &bounds, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    if (previous)
        SelectObject(dc, previous);
    if (font)
        DeleteObject(font);
}
} // namespace

void DrawPrivacyNotice(HWND window, HDC dc, HMODULE module)
{
    RECT client{};
    if (!GetClientRect(window, &client) || client.right <= 0 || client.bottom <= 0)
        return;

    const int saved = SaveDC(dc);
    SetDCBrushColor(dc, RGB(12, 21, 35));
    FillRect(dc, &client, static_cast<HBRUSH>(GetStockObject(DC_BRUSH)));
    SetBkMode(dc, TRANSPARENT);

    // Size relative to each monitor, including portrait displays. Keep text
    // independent of the icon so the local exit hint always has its own line.
    const int width = client.right;
    const int center = client.bottom / 2;
    const int unit = std::max(1, std::min(width / 48, static_cast<int>(client.bottom) / 44));
    const int side = std::min(256, 6 * unit);
    HICON logo = static_cast<HICON>(LoadImageW(module, MAKEINTRESOURCEW(IDI_IDESK),
                                               IMAGE_ICON, side, side, LR_DEFAULTCOLOR));
    if (logo)
    {
        DrawIconEx(dc, (width - side) / 2, center - 6 * unit - side / 2,
                   logo, side, side, 0, nullptr, DI_NORMAL);
        DestroyIcon(logo);
    }

    const bool chinese = PRIMARYLANGID(GetUserDefaultUILanguage()) == LANG_CHINESE;
    const wchar_t* family = chinese ? L"Microsoft YaHei UI" : L"Segoe UI";
    const auto line = [=](int offset) {
        const int top = center + offset * unit;
        return RECT{0, top, width, top + 3 * unit};
    };
    DrawLine(dc, line(-3), L"iDesk", L"Segoe UI", 3 * unit / 2, FW_SEMIBOLD, RGB(114, 201, 255));
    DrawLine(dc, line(0), chinese ? L"隐私模式已开启" : L"Privacy mode is on",
             family, 2 * unit, FW_SEMIBOLD, RGB(246, 249, 255));
    DrawLine(dc, line(3), chinese ? L"远程会话进行中，本机屏幕已遮挡" : L"A remote session is active. This screen is hidden.",
             family, unit, FW_NORMAL, RGB(184, 200, 223));
    DrawLine(dc, line(7), chinese ? L"按 Ctrl + P 退出隐私模式" : L"Press Ctrl + P to exit privacy mode",
             family, 5 * unit / 4, FW_SEMIBOLD, RGB(114, 201, 255));
    if (saved)
        RestoreDC(dc, saved);
}
