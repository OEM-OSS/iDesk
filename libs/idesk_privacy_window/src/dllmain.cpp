// Mainly from [MobileShell](https://github.com/ADeltaX/MobileShell)

// Derived from the MIT-licensed window component at ecd8d6a139eee76845ea66423fb739af450fda90.
// See LICENSE. The privacy notice is drawn from iDesk's own resources.

#include "privacy_notice.h"
#include <algorithm>
#include <stdio.h>
#include <tchar.h>
#include <vector>

enum ZBID
{
	ZBID_DEFAULT = 0,
	ZBID_DESKTOP = 1,
	ZBID_UIACCESS = 2,
	ZBID_IMMERSIVE_IHM = 3,
	ZBID_IMMERSIVE_NOTIFICATION = 4,
	ZBID_IMMERSIVE_APPCHROME = 5,
	ZBID_IMMERSIVE_MOGO = 6,
	ZBID_IMMERSIVE_EDGY = 7,
	ZBID_IMMERSIVE_INACTIVEMOBODY = 8,
	ZBID_IMMERSIVE_INACTIVEDOCK = 9,
	ZBID_IMMERSIVE_ACTIVEMOBODY = 10,
	ZBID_IMMERSIVE_ACTIVEDOCK = 11,
	ZBID_IMMERSIVE_BACKGROUND = 12,
	ZBID_IMMERSIVE_SEARCH = 13,
	ZBID_GENUINE_WINDOWS = 14,
	ZBID_IMMERSIVE_RESTRICTED = 15,
	ZBID_SYSTEM_TOOLS = 16,
	ZBID_LOCK = 17,
	ZBID_ABOVELOCK_UX = 18,
};

const TCHAR* WindowTitle = _T("IDeskPrivacyWindow");
const TCHAR* ClassName = _T("IDeskPrivacyWindowClass");
constexpr UINT WM_IDESK_REFRESH_WINDOWS = WM_APP + 1;
constexpr UINT WM_IDESK_SHUTDOWN_WINDOWS = WM_APP + 2;
constexpr UINT WM_IDESK_SHOW_WINDOWS = WM_APP + 3;
constexpr UINT WM_IDESK_HIDE_WINDOWS = WM_APP + 4;

typedef enum tagDWMWINDOWATTRIBUTE {
	DWMWA_NCRENDERING_ENABLED = 1,
	DWMWA_NCRENDERING_POLICY,
	DWMWA_TRANSITIONS_FORCEDISABLED,
	DWMWA_ALLOW_NCPAINT,
	DWMWA_CAPTION_BUTTON_BOUNDS,
	DWMWA_NONCLIENT_RTL_LAYOUT,
	DWMWA_FORCE_ICONIC_REPRESENTATION,
	DWMWA_FLIP3D_POLICY,
	DWMWA_EXTENDED_FRAME_BOUNDS,
	DWMWA_HAS_ICONIC_BITMAP,
	DWMWA_DISALLOW_PEEK,
	DWMWA_EXCLUDED_FROM_PEEK,
	DWMWA_CLOAK,
	DWMWA_CLOAKED,
	DWMWA_FREEZE_REPRESENTATION,
	DWMWA_PASSIVE_UPDATE_MODE,
	DWMWA_USE_HOSTBACKDROPBRUSH,
	DWMWA_USE_IMMERSIVE_DARK_MODE = 20,
	DWMWA_WINDOW_CORNER_PREFERENCE = 33,
	DWMWA_BORDER_COLOR,
	DWMWA_CAPTION_COLOR,
	DWMWA_TEXT_COLOR,
	DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
	DWMWA_SYSTEMBACKDROP_TYPE,
	DWMWA_LAST,
} DWMWINDOWATTRIBUTE;

typedef HWND(WINAPI* CreateWindowInBand)(_In_ DWORD dwExStyle, _In_opt_ ATOM atom, _In_opt_ LPCWSTR lpWindowName, _In_ DWORD dwStyle, _In_ int X, _In_ int Y, _In_ int nWidth, _In_ int nHeight, _In_opt_ HWND hWndParent, _In_opt_ HMENU hMenu, _In_opt_ HINSTANCE hInstance, _In_opt_ LPVOID lpParam, DWORD band);
typedef HRESULT(WINAPI* DwmSetWindowAttributeFunc)(HWND hwnd, DWMWINDOWATTRIBUTE dwAttribute, LPCVOID pvAttribute, DWORD cbAttribute);

// Window handles are owned by the privacy window thread. DllMain must not read
// g_hwnds; it signals the thread with PostThreadMessage instead.
std::vector<HWND> g_hwnds;
ATOM g_privacy_window_atom = 0;
HMODULE g_module = nullptr;
UINT g_zbid = ZBID_DEFAULT;
volatile LONG g_window_thread_id = 0;
// These window-state flags are read and written only on the privacy window thread.
bool g_refresh_pending = false;
bool g_refreshing_windows = false;
bool g_shutting_down_windows = false;
bool g_show_windows_after_refresh = false;
bool g_privacy_windows_visible = false;

BOOL IsWindowsVersionOrGreater(
	DWORD os_major,
	DWORD os_minor,
	DWORD build_number,
	WORD service_pack_major,
	WORD service_pack_minor);
HRESULT SetDwmBoolWindowAttribute(HWND hwnd, DWMWINDOWATTRIBUTE attribute, BOOL enabled);
HWND CreateWin(HMODULE hModule, UINT zbid, const TCHAR* title, const TCHAR* classname, const RECT& monitorRect);
bool CreatePrivacyWindows(HMODULE hModule, UINT zbid, bool showWindows);
bool RefreshPrivacyWindows(HMODULE hModule, UINT zbid);
void SchedulePrivacyWindowRefresh();
bool HandlePrivacyThreadMessage(UINT message);
bool PostPrivacyThreadMessage(UINT message, bool reportError);
DWORD GetPrivacyWindowThreadId();
bool RemovePrivacyWindow(HWND hwnd);
bool DestroyPrivacyWindowsFrom(size_t begin);
HWND FailCreatedWindow(HWND hwnd, const TCHAR* caption);
void SetPrivacyWindowsVisible(bool visible);
void DebugLogLastError(const TCHAR* caption);
DWORD FinishPrivacyThread(DWORD result);

LRESULT CALLBACK PrivacyWindowProc(HWND hwnd, UINT message, WPARAM wParam, LPARAM lParam)
{
	switch (message)
	{
	case WM_CREATE:
		break;

	case WM_DESTROY:
		if (!g_refreshing_windows && !g_shutting_down_windows)
		{
			if (FALSE != IsWindowVisible(hwnd))
			{
				g_show_windows_after_refresh = true;
			}
			if (RemovePrivacyWindow(hwnd))
			{
				SchedulePrivacyWindowRefresh();
			}
		}
		break;
	case WM_DISPLAYCHANGE:
	case WM_SETTINGCHANGE:
		SchedulePrivacyWindowRefresh();
		break;
	case WM_IDESK_REFRESH_WINDOWS:
	case WM_IDESK_SHOW_WINDOWS:
	case WM_IDESK_HIDE_WINDOWS:
		(void)HandlePrivacyThreadMessage(message);
		break;

	case WM_WINDOWPOSCHANGING:
		return 0;
	case WM_CLOSE:
		HANDLE myself;
		myself = OpenProcess(PROCESS_ALL_ACCESS, false, GetCurrentProcessId());
		TerminateProcess(myself, 0);
		return true;

	case WM_PAINT:
		{
			PAINTSTRUCT ps;
			HDC hdc = BeginPaint(hwnd, &ps);
			if (hdc)
			{
				DrawPrivacyNotice(hwnd, hdc, g_module);
				EndPaint(hwnd, &ps);
			}
		}
		break;

	default:
		break;
	}

	return DefWindowProc(hwnd, message, wParam, lParam);
}

void ShowErrorMsg(const TCHAR* caption)
{
	DWORD code = GetLastError();
	TCHAR msg[256] = { 0, };
	FormatMessage(FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
		NULL, code, MAKELANGID(LANG_NEUTRAL, SUBLANG_DEFAULT),
		msg, (sizeof(msg) / sizeof(msg[0])), NULL);

	TCHAR buf[1024] = { 0, };
	_sntprintf_s(buf, sizeof(buf) / sizeof(buf[0]), _TRUNCATE, _T("%s: %s, code 0x%x\n"), caption, msg, code);
	OutputDebugString(buf);
}

HWND CreateWin(HMODULE hModule, UINT zbid, const TCHAR* title, const TCHAR* classname, const RECT& monitorRect)
{
	HINSTANCE hInstance = hModule;
	WNDCLASSEX wndParentClass;

	wndParentClass.cbSize = sizeof(WNDCLASSEX);
	wndParentClass.cbClsExtra = 0;
	wndParentClass.cbWndExtra = 0;
	wndParentClass.hIcon = NULL;
	wndParentClass.lpszMenuName = NULL;
	wndParentClass.hIconSm = NULL;
	wndParentClass.lpfnWndProc = PrivacyWindowProc;
	wndParentClass.hInstance = hInstance;
	wndParentClass.style = CS_HREDRAW | CS_VREDRAW;
	wndParentClass.hCursor = LoadCursor(0, IDC_ARROW);
	wndParentClass.hbrBackground = (HBRUSH)GetStockObject(BLACK_BRUSH);
	wndParentClass.lpszClassName = classname;

	auto class_atom = g_privacy_window_atom;
	if (class_atom == 0)
	{
		class_atom = RegisterClassEx(&wndParentClass);
		if (class_atom == 0)
		{
			ShowErrorMsg(_T("RegisterClassEx"));
			return nullptr;
		}
		g_privacy_window_atom = class_atom;
	}

	const auto hpath = GetModuleHandle(_T("user32.dll"));
	if (hpath == 0)
	{
		ShowErrorMsg(_T("GetModuleHandle user32.dll"));
		return nullptr;
	}

	const auto pCreateWindowInBand = CreateWindowInBand(GetProcAddress(hpath, "CreateWindowInBand"));
	if (!pCreateWindowInBand)
	{
		ShowErrorMsg(_T("GetProcAddress CreateWindowInBand"));
		return nullptr;
	}

	HWND hwnd = pCreateWindowInBand(
		WS_EX_TOPMOST | WS_EX_NOACTIVATE,
		class_atom,
		NULL,
		0x80000000,
		0, 0, 0, 0,
		NULL,
		NULL,
		wndParentClass.hInstance,
		LPVOID(class_atom),
		zbid);
	if (!hwnd)
	{
		ShowErrorMsg(_T("CreateWindowInBand"));
		return nullptr;
	}

	if (FALSE == SetWindowText(hwnd, title))
	{
		return FailCreatedWindow(hwnd, _T("SetWindowText"));
	}

	if (0 == SetWindowPos(
		hwnd,
		nullptr,
		monitorRect.left,
		monitorRect.top,
		monitorRect.right - monitorRect.left,
		monitorRect.bottom - monitorRect.top,
		SWP_NOZORDER | SWP_NOACTIVATE))
	{
		return FailCreatedWindow(hwnd, _T("SetWindowPos"));
	}

	auto setLongRes = SetWindowLong(
		hwnd,
		GWL_EXSTYLE,
		GetWindowLong(hwnd, GWL_EXSTYLE) | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE);
	if (0 == setLongRes)
	{
		return FailCreatedWindow(hwnd, _T("SetWindowLong"));
	}

	// Keep the layered window fully opaque while enabling transparent click-through.
	if (FALSE == SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA))
	{
		return FailCreatedWindow(hwnd, _T("SetLayeredWindowAttributes"));
	}

	// Keep the privacy overlay visible when taskbar Peek previews another window.
	// Do not use DWMWA_CLOAK here because it hides the privacy window itself.
	if (FAILED(SetDwmBoolWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, TRUE)))
	{
		return FailCreatedWindow(hwnd, _T("SetDwmBoolWindowAttribute DWMWA_EXCLUDED_FROM_PEEK"));
	}

	if (IsWindowsVersionOrGreater(10, 0, 19041, 0, 0) == TRUE)
	{
		(void)SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
	}

	if (FALSE == UpdateWindow(hwnd))
	{
		return FailCreatedWindow(hwnd, _T("UpdateWindow"));
	}

	return hwnd;
}

HRESULT SetDwmBoolWindowAttribute(HWND hwnd, DWMWINDOWATTRIBUTE attribute, BOOL enabled) {
	HRESULT result;
	bool loadedDwmapi = false;
	HMODULE hMod = GetModuleHandle(TEXT("dwmapi.dll"));
	if (!hMod) {
		hMod = LoadLibrary(TEXT("dwmapi.dll"));
		loadedDwmapi = hMod != nullptr;
	}
	if (hMod) {
		DwmSetWindowAttributeFunc pDwmSetWindowAttribute = (DwmSetWindowAttributeFunc)GetProcAddress(hMod, "DwmSetWindowAttribute");
		if (pDwmSetWindowAttribute) {
			result = pDwmSetWindowAttribute(hwnd, attribute, &enabled, sizeof(enabled));
			if (FAILED(result)) {
				SetLastError(HRESULT_CODE(result));
			}
		}
		else {
			result = HRESULT_FROM_WIN32(GetLastError());
		}
		if (loadedDwmapi) {
			FreeLibrary(hMod);
		}
	}
	else {
		result = HRESULT_FROM_WIN32(GetLastError());
	}
	return result;
}

void DebugLogLastError(const TCHAR* caption)
{
	DWORD code = GetLastError();
	TCHAR msg[512] = { 0, };
	_sntprintf_s(msg, sizeof(msg) / sizeof(msg[0]), _TRUNCATE, _T("%s, code 0x%x\n"), caption, code);
	OutputDebugString(msg);
}

BOOL CALLBACK EnumMonitorRectProc(HMONITOR hmon, HDC, LPRECT, LPARAM lParam)
{
	auto rects = reinterpret_cast<std::vector<RECT> *>(lParam);
	MONITORINFO mi = { sizeof(mi) };
	if (0 == GetMonitorInfo(hmon, &mi))
	{
		DebugLogLastError(_T("GetMonitorInfo"));
		return FALSE;
	}
	rects->push_back(mi.rcMonitor);
	return TRUE;
}

bool GetMonitorRects(std::vector<RECT>& rects)
{
	rects.clear();
	return FALSE != EnumDisplayMonitors(nullptr, nullptr, EnumMonitorRectProc, reinterpret_cast<LPARAM>(&rects));
}

DWORD GetPrivacyWindowThreadId()
{
	return static_cast<DWORD>(InterlockedCompareExchange(&g_window_thread_id, 0, 0));
}

bool PostPrivacyThreadMessage(UINT message, bool reportError)
{
	const auto threadId = GetPrivacyWindowThreadId();
	if (threadId == 0)
	{
		return false;
	}
	if (FALSE == PostThreadMessage(threadId, message, NULL, NULL))
	{
		if (reportError)
		{
			ShowErrorMsg(_T("PostThreadMessage"));
		}
		return false;
	}
	return true;
}

void SchedulePrivacyWindowRefresh()
{
	if (g_refresh_pending)
	{
		return;
	}
	g_refresh_pending = true;
	if (!PostPrivacyThreadMessage(WM_IDESK_REFRESH_WINDOWS, true))
	{
		g_refresh_pending = false;
	}
}

bool RemovePrivacyWindow(HWND hwnd)
{
	const auto it = std::find(g_hwnds.begin(), g_hwnds.end(), hwnd);
	if (it == g_hwnds.end())
	{
		return false;
	}
	g_hwnds.erase(it);
	return true;
}

bool IsAnyPrivacyWindowVisible()
{
	for (auto hwnd : g_hwnds)
	{
		if (FALSE != IsWindowVisible(hwnd))
		{
			return true;
		}
	}
	return false;
}

void SetPrivacyWindowsVisible(bool visible)
{
	g_privacy_windows_visible = visible;
	if (!visible)
	{
		g_show_windows_after_refresh = false;
	}
	for (auto hwnd : g_hwnds)
	{
		ShowWindow(hwnd, visible ? SW_SHOW : SW_HIDE);
	}
}

bool ResizePrivacyWindow(HWND hwnd, const RECT& monitorRect)
{
	if (0 == SetWindowPos(
		hwnd,
		nullptr,
		monitorRect.left,
		monitorRect.top,
		monitorRect.right - monitorRect.left,
		monitorRect.bottom - monitorRect.top,
		SWP_NOZORDER | SWP_NOACTIVATE))
	{
		ShowErrorMsg(_T("SetWindowPos"));
		return false;
	}
	InvalidateRect(hwnd, nullptr, TRUE);
	return true;
}

bool DestroyPrivacyWindowsFrom(size_t begin)
{
	g_refreshing_windows = true;
	bool ok = true;
	std::vector<HWND> remaining(g_hwnds.begin(), g_hwnds.begin() + begin);
	for (size_t i = begin; i < g_hwnds.size(); ++i)
	{
		const auto hwnd = g_hwnds[i];
		if (FALSE == DestroyWindow(hwnd))
		{
			ShowErrorMsg(_T("DestroyWindow"));
			ok = false;
			if (FALSE != IsWindow(hwnd))
			{
				remaining.push_back(hwnd);
			}
		}
	}
	g_refreshing_windows = false;
	g_hwnds.swap(remaining);
	return ok;
}

HWND FailCreatedWindow(HWND hwnd, const TCHAR* caption)
{
	ShowErrorMsg(caption);
	if (hwnd)
	{
		const auto wasRefreshing = g_refreshing_windows;
		g_refreshing_windows = true;
		DestroyWindow(hwnd);
		g_refreshing_windows = wasRefreshing;
	}
	return nullptr;
}

bool CreatePrivacyWindows(HMODULE hModule, UINT zbid, bool showWindows)
{
	std::vector<RECT> monitorRects;
	if (!GetMonitorRects(monitorRects))
	{
		ShowErrorMsg(_T("EnumDisplayMonitors"));
		return false;
	}
	if (monitorRects.empty())
	{
		return false;
	}

	const auto createdBegin = g_hwnds.size();
	for (const auto& monitorRect : monitorRects)
	{
		auto hwnd = CreateWin(hModule, zbid, WindowTitle, ClassName, monitorRect);
		if (!hwnd)
		{
			(void)DestroyPrivacyWindowsFrom(createdBegin);
			return false;
		}
		if (showWindows)
		{
			ShowWindow(hwnd, SW_SHOW);
		}
		g_hwnds.push_back(hwnd);
	}
	return true;
}

bool RefreshPrivacyWindows(HMODULE hModule, UINT zbid)
{
	if (g_shutting_down_windows)
	{
		return true;
	}

	std::vector<RECT> monitorRects;
	if (!GetMonitorRects(monitorRects))
	{
		ShowErrorMsg(_T("EnumDisplayMonitors"));
		return false;
	}
	if (monitorRects.empty())
	{
		return false;
	}

	const bool showWindows = g_show_windows_after_refresh || g_privacy_windows_visible || IsAnyPrivacyWindowVisible();
	const auto createdBegin = g_hwnds.size();
	for (size_t i = 0; i < monitorRects.size(); ++i)
	{
		if (i < g_hwnds.size())
		{
			if (!ResizePrivacyWindow(g_hwnds[i], monitorRects[i]))
			{
				return false;
			}
			continue;
		}

		auto hwnd = CreateWin(hModule, zbid, WindowTitle, ClassName, monitorRects[i]);
		if (!hwnd)
		{
			(void)DestroyPrivacyWindowsFrom(createdBegin);
			return false;
		}
		if (showWindows)
		{
			ShowWindow(hwnd, SW_SHOW);
		}
		g_hwnds.push_back(hwnd);
	}

	if (g_hwnds.size() > monitorRects.size())
	{
		const bool ok = DestroyPrivacyWindowsFrom(monitorRects.size());
		if (ok)
		{
			g_show_windows_after_refresh = false;
		}
		return ok;
	}
	g_show_windows_after_refresh = false;
	return true;
}

bool HandlePrivacyThreadMessage(UINT message)
{
	switch (message)
	{
	case WM_IDESK_REFRESH_WINDOWS:
		g_refresh_pending = false;
		(void)RefreshPrivacyWindows(g_module, g_zbid);
		return true;
	case WM_IDESK_SHOW_WINDOWS:
		SetPrivacyWindowsVisible(true);
		return true;
	case WM_IDESK_HIDE_WINDOWS:
		SetPrivacyWindowsVisible(false);
		return true;
	case WM_IDESK_SHUTDOWN_WINDOWS:
		g_shutting_down_windows = true;
		(void)DestroyPrivacyWindowsFrom(0);
		PostQuitMessage(0);
		return true;
	default:
		return false;
	}
}

DWORD FinishPrivacyThread(DWORD result)
{
	InterlockedExchange(&g_window_thread_id, 0);
	return result;
}

DWORD WINAPI PrivacyWindowThread(LPVOID lpParam)
{
	g_module = reinterpret_cast<HMODULE>(lpParam);

	MSG msg;
	PeekMessage(&msg, nullptr, WM_USER, WM_USER, PM_NOREMOVE);
	InterlockedExchange(&g_window_thread_id, GetCurrentThreadId());

	g_zbid = ZBID_ABOVELOCK_UX;

	if (!CreatePrivacyWindows(g_module, g_zbid, false))
	{
		return FinishPrivacyThread(0);
	}

	while (GetMessage(&msg, nullptr, 0, 0))
	{
		if (HandlePrivacyThreadMessage(msg.message))
		{
			continue;
		}
		TranslateMessage(&msg);
		DispatchMessage(&msg);
	}

	return FinishPrivacyThread(0);
}

// https://docs.microsoft.com/en-us/windows/win32/dlls/dllmain
BOOL APIENTRY DllMain(HMODULE hModule, DWORD  ulReasonForCall, LPVOID lpReserved)
{
	// https://tbhaxor.com/loading-dlls-using-cpp-in-windows/
	switch (ulReasonForCall)
	{
	case DLL_PROCESS_ATTACH:
		// Initialize once for each new process.
		{
			if (FALSE == DisableThreadLibraryCalls(hModule))
			{
				DebugLogLastError(_T("DisableThreadLibraryCalls"));
			}

			HANDLE thread = CreateThread(nullptr, 0, PrivacyWindowThread, hModule, NULL, NULL);
			if (thread)
			{
				CloseHandle(thread);
			}
			else
			{
				DebugLogLastError(_T("CreateThread"));
			}
		}
		break;
	case DLL_THREAD_ATTACH:
		// Do thread-specific initialization.
		break;
	case DLL_THREAD_DETACH:
		// Do thread-specific cleanup.
		break;
	case DLL_PROCESS_DETACH:
		// Perform any necessary cleanup.
		if (lpReserved == nullptr)
		{
			// Dynamic FreeLibrary unload is unsupported and best-effort only.
			// iDesk tears this broker down by terminating the host process,
			// and waiting for the privacy thread here would run under the loader lock.
			(void)PostPrivacyThreadMessage(WM_IDESK_SHUTDOWN_WINDOWS, false);
		}
		break;
	default:
		break;
	}

	return TRUE;
}

// https://github.com/nodejs/node-convergence-archive/blob/e11fe0c2777561827cdb7207d46b0917ef3c42a7/deps/uv/src/win/util.c#L780
BOOL IsWindowsVersionOrGreater(
	DWORD os_major,
	DWORD os_minor,
	DWORD build_number,
	WORD service_pack_major,
	WORD service_pack_minor)
{
	OSVERSIONINFOEX osvi;
	DWORDLONG condition_mask = 0;
	int op = VER_GREATER_EQUAL;

	/* Initialize the OSVERSIONINFOEX structure. */
	ZeroMemory(&osvi, sizeof(OSVERSIONINFOEX));
	osvi.dwOSVersionInfoSize = sizeof(OSVERSIONINFOEX);
	osvi.dwMajorVersion = os_major;
	osvi.dwMinorVersion = os_minor;
	osvi.dwBuildNumber = build_number;
	osvi.wServicePackMajor = service_pack_major;
	osvi.wServicePackMinor = service_pack_minor;

	/* Initialize the condition mask. */
	VER_SET_CONDITION(condition_mask, VER_MAJORVERSION, op);
	VER_SET_CONDITION(condition_mask, VER_MINORVERSION, op);
	VER_SET_CONDITION(condition_mask, VER_SERVICEPACKMAJOR, op);
	VER_SET_CONDITION(condition_mask, VER_SERVICEPACKMINOR, op);

	/* Perform the test. */
	return VerifyVersionInfo(
		&osvi,
		VER_MAJORVERSION | VER_MINORVERSION |
		VER_SERVICEPACKMAJOR | VER_SERVICEPACKMINOR,
		condition_mask);
}
