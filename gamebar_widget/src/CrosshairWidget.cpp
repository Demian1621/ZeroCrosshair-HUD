// Widget nativo C++/WinRT unificado a pantalla completa para Xbox Game Bar
// (cero .NET, cero WebView, 0.0% CPU en reposo, 0 bytes extra de bitmap).
//
// Un solo widget transparente (`ZeroCrosshair HUD`) que ocupa el máximo viewport permitido
// por Xbox Game Bar desde que se abre en `Foreground` (evitando Microsoft SDK Issue #48,
// donde `TryResizeWindowAsync` en `PinnedOnly` no expande el clipping region) y renderiza:
//   1. Mira táctica exactamente en el centro del monitor (`Local\ZeroCrosshair_GameBar_Surface_v1`)
//      compensando cualquier corrimiento del marco mediante `WindowBounds`.
//   2. Contador de FPS ETW (`Local\ZeroCrosshair_GameBar_Fps_Surface_v1`) anclado a las 6
//      esquinas/bordes reales de la pantalla (`offset_x`: 0=ArrIzq .. 5=AbjDer).
//
// Seguridad: si Click-Through (Mouse) está apagado al cerrar Win+G (`PinnedOnly`), el widget se
// minimiza automáticamente para nunca bloquear clics sobre el escritorio o el juego.

#include <windows.h>
#include <unknwn.h>
#include <winrt/Windows.ApplicationModel.Activation.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <winrt/Windows.Graphics.Display.h>
#include <winrt/Windows.Storage.h>
#include <winrt/Windows.Storage.Streams.h>
#include <winrt/Windows.UI.h>
#include <winrt/Windows.UI.Core.h>
#include <winrt/Windows.UI.Xaml.h>
#include <winrt/Windows.UI.Xaml.Controls.h>
#include <winrt/Windows.UI.Xaml.Media.h>
#include <winrt/Windows.UI.Xaml.Media.Imaging.h>
#include <winrt/Microsoft.Gaming.XboxGameBar.h>

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstring>
#include <cwchar>
#include <memory>
#include <string>
#include <thread>
#include <vector>

using namespace winrt;
using namespace Windows::ApplicationModel::Activation;
using namespace Windows::Foundation;
using namespace Windows::Graphics::Display;
using namespace Windows::Storage::Streams;
using namespace Windows::UI::Core;
using namespace Windows::UI::Xaml;
using namespace Windows::UI::Xaml::Controls;
using namespace Windows::UI::Xaml::Media;
using namespace Windows::UI::Xaml::Media::Imaging;
using namespace Microsoft::Gaming::XboxGameBar;

namespace
{
    constexpr uint32_t kGameBarMagic = 0x5A434742; // "ZCGB"
    constexpr uint32_t kGameBarVersion = 1;
    constexpr size_t kMaxPixelBytes = 512 * 512 * 4;

    struct SharedSurfaceHeader
    {
        uint32_t magic;
        uint32_t version;
        uint32_t seq;
        uint32_t visible;
        uint32_t width;
        uint32_t height;
        int32_t offset_x;
        int32_t offset_y;
        uint32_t pixel_bytes;
    };

    constexpr size_t kMappingBytes = sizeof(SharedSurfaceHeader) + kMaxPixelBytes;

    void WriteWidgetDiag(wchar_t const* step, int32_t hr, wchar_t const* msg)
    {
        try
        {
            auto folder = Windows::Storage::ApplicationData::Current().LocalFolder().Path();
            std::wstring path = std::wstring(folder.c_str()) + L"\\widget_diag.log";
            CREATEFILE2_EXTENDED_PARAMETERS params{};
            params.dwSize = sizeof(params);
            params.dwFileAttributes = FILE_ATTRIBUTE_NORMAL;
            HANDLE h = ::CreateFile2(path.c_str(), FILE_APPEND_DATA, FILE_SHARE_READ | FILE_SHARE_WRITE, OPEN_ALWAYS, &params);
            if (h != INVALID_HANDLE_VALUE)
            {
                wchar_t buf[512]{};
                int n = std::swprintf(buf, 512, L"[%ls] hr=0x%08X %ls\r\n", step, static_cast<unsigned>(hr), msg ? msg : L"");
                if (n > 0)
                {
                    DWORD written = 0;
                    ::WriteFile(h, buf, static_cast<DWORD>(n * sizeof(wchar_t)), &written, nullptr);
                }
                ::CloseHandle(h);
            }
        }
        catch (...) {}
    }

    void WriteWidgetStateSnapshot(wchar_t const* filename, wchar_t const* line)
    {
        try
        {
            auto folder = Windows::Storage::ApplicationData::Current().LocalFolder().Path();
            std::wstring path = std::wstring(folder.c_str()) + L"\\" + filename;
            CREATEFILE2_EXTENDED_PARAMETERS params{};
            params.dwSize = sizeof(params);
            params.dwFileAttributes = FILE_ATTRIBUTE_NORMAL;
            HANDLE h = ::CreateFile2(path.c_str(), GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, CREATE_ALWAYS, &params);
            if (h != INVALID_HANDLE_VALUE)
            {
                DWORD written = 0;
                const DWORD bytes = static_cast<DWORD>(std::wcslen(line) * sizeof(wchar_t));
                ::WriteFile(h, line, bytes, &written, nullptr);
                ::CloseHandle(h);
            }
        }
        catch (...) {}
    }

    struct SharedChannel
    {
        std::wstring mapName;
        std::wstring updateName;
        HANDLE hMap{ nullptr };
        HANDLE hUpdate{ nullptr };
        void* view{ nullptr };
        uint32_t lastSeq{ 0 };
        std::vector<uint8_t> staging;

        bool IsConnected() const { return hMap && hUpdate && view; }

        bool TryConnect()
        {
            if (IsConnected())
                return true;

            hMap = ::OpenFileMappingW(FILE_MAP_READ, FALSE, mapName.c_str());
            hUpdate = ::OpenEventW(SYNCHRONIZE, FALSE, updateName.c_str());
            if (!hMap || !hUpdate)
            {
                Disconnect();
                return false;
            }
            view = ::MapViewOfFile(hMap, FILE_MAP_READ, 0, 0, kMappingBytes);
            if (!view)
            {
                Disconnect();
                return false;
            }
            return true;
        }

        void Disconnect()
        {
            if (view) { ::UnmapViewOfFile(view); view = nullptr; }
            if (hUpdate) { ::CloseHandle(hUpdate); hUpdate = nullptr; }
            if (hMap) { ::CloseHandle(hMap); hMap = nullptr; }
        }

        bool TryRead(SharedSurfaceHeader& outHdr, std::vector<uint8_t>& outPixels)
        {
            if (!view)
                return false;
            SharedSurfaceHeader hdr{};
            std::memcpy(&hdr, view, sizeof(hdr));
            MemoryBarrier();

            if (hdr.magic != kGameBarMagic || hdr.version != kGameBarVersion || hdr.seq == lastSeq)
                return false;
            if (hdr.pixel_bytes > kMaxPixelBytes)
                return false;

            lastSeq = hdr.seq;
            staging.resize(hdr.pixel_bytes);
            if (hdr.pixel_bytes > 0)
            {
                const auto* src = static_cast<const uint8_t*>(view) + sizeof(SharedSurfaceHeader);
                std::memcpy(staging.data(), src, hdr.pixel_bytes);
            }
            outHdr = hdr;
            outPixels = staging;
            return true;
        }

        ~SharedChannel() { Disconnect(); }
    };

    class UnifiedHudWidgetHost : public std::enable_shared_from_this<UnifiedHudWidgetHost>
    {
    public:
        UnifiedHudWidgetHost(
            XboxGameBarWidget widget,
            CoreDispatcher dispatcher,
            CoreWindow coreWindow)
            : m_widget(std::move(widget))
            , m_dispatcher(std::move(dispatcher))
            , m_coreWindow(std::move(coreWindow))
        {
            // Capa 1: Mira táctica centrada (cero texto, solo bitmap premultiplicado).
            m_reticleImage.Stretch(Stretch::None);
            m_reticleImage.HorizontalAlignment(HorizontalAlignment::Center);
            m_reticleImage.VerticalAlignment(VerticalAlignment::Center);
            m_reticleImage.RenderTransform(m_reticleTranslate);
            m_reticleImage.Visibility(Visibility::Collapsed);
            m_reticleImage.IsHitTestVisible(false);

            // Capa 2: Contador FPS anclado dinámicamente a cualquiera de las 6 esquinas/bordes
            // (0px de margen vertical porque Game Bar ya reserva su franja superior/inferior).
            m_fpsImage.Stretch(Stretch::None);
            m_fpsImage.HorizontalAlignment(HorizontalAlignment::Left);
            m_fpsImage.VerticalAlignment(VerticalAlignment::Top);
            m_fpsImage.Margin(Thickness{ 2.0, 0.0, 2.0, 0.0 });
            m_fpsImage.Visibility(Visibility::Collapsed);
            m_fpsImage.IsHitTestVisible(false);

            m_root.Background(SolidColorBrush(Windows::UI::Colors::Transparent()));
            m_root.HorizontalAlignment(HorizontalAlignment::Center);
            m_root.VerticalAlignment(VerticalAlignment::Center);
            m_root.IsHitTestVisible(false);
            m_root.Children().Append(m_reticleImage);
            m_root.Children().Append(m_fpsImage);

            // Señaliza al daemon/editor Rust que el widget unificado está activo.
            m_aliveEvent = ::CreateEventW(nullptr, TRUE, TRUE, L"Local\\ZeroCrosshair_GameBar_Alive_v1");
            m_stopEvent = ::CreateEventW(nullptr, TRUE, FALSE, nullptr);
        }

        void Start()
        {
            if (m_widget)
            {
                try
                {
                    m_widget.HorizontalResizeSupported(true);
                    m_widget.VerticalResizeSupported(true);
                    m_widget.MinWindowSize(Size{ 320.0f, 240.0f });
                    m_widget.MaxWindowSize(Size{ 7680.0f, 4320.0f });
                }
                catch (...) {}

                std::weak_ptr<UnifiedHudWidgetHost> weak = shared_from_this();

                m_displayModeRevoker = m_widget.GameBarDisplayModeChanged(
                    winrt::auto_revoke,
                    [weak](auto&&, auto&&) {
                        if (auto self = weak.lock())
                        {
                            self->m_dispatcher.RunAsync(CoreDispatcherPriority::Normal, [weak]() {
                                if (auto s = weak.lock()) s->SyncWindowPresentation(true);
                            });
                        }
                    });
                m_pinnedRevoker = m_widget.PinnedChanged(
                    winrt::auto_revoke,
                    [weak](auto&&, auto&&) {
                        if (auto self = weak.lock())
                        {
                            self->m_dispatcher.RunAsync(CoreDispatcherPriority::Normal, [weak]() {
                                if (auto s = weak.lock()) s->SyncWindowPresentation(true);
                            });
                        }
                    });
                m_clickThroughRevoker = m_widget.ClickThroughEnabledChanged(
                    winrt::auto_revoke,
                    [weak](auto&&, auto&&) {
                        if (auto self = weak.lock())
                        {
                            self->m_dispatcher.RunAsync(CoreDispatcherPriority::Normal, [weak]() {
                                if (auto s = weak.lock()) s->SyncWindowPresentation(true);
                            });
                        }
                    });
                m_windowBoundsRevoker = m_widget.WindowBoundsChanged(
                    winrt::auto_revoke,
                    [weak](auto&&, auto&&) {
                        if (auto self = weak.lock())
                        {
                            self->m_dispatcher.RunAsync(CoreDispatcherPriority::Normal, [weak]() {
                                if (auto s = weak.lock()) s->UpdateCanvasAndReticleGeometry();
                            });
                        }
                    });
            }

            if (m_coreWindow)
            {
                std::weak_ptr<UnifiedHudWidgetHost> weak = shared_from_this();
                m_sizeChangedRevoker = m_coreWindow.SizeChanged(
                    winrt::auto_revoke,
                    [weak](auto&&, auto&&) {
                        if (auto self = weak.lock())
                        {
                            self->UpdateCanvasAndReticleGeometry();
                        }
                    });
            }

            try
            {
                std::weak_ptr<UnifiedHudWidgetHost> weak = shared_from_this();
                auto disp = DisplayInformation::GetForCurrentView();
                m_dpiChangedRevoker = disp.DpiChanged(
                    winrt::auto_revoke,
                    [weak](auto&&, auto&&) {
                        if (auto self = weak.lock()) self->SyncWindowPresentation(true);
                    });
                m_displayInvalidatedRevoker = disp.DisplayContentsInvalidated(
                    winrt::auto_revoke,
                    [weak](auto&&, auto&&) {
                        if (auto self = weak.lock()) self->SyncWindowPresentation(true);
                    });
            }
            catch (...) {}

            SyncWindowPresentation(true);
            m_worker = std::thread([this]() { WorkerLoop(); });
        }

        ~UnifiedHudWidgetHost()
        {
            Shutdown();
        }

        Grid Root() const { return m_root; }

        void Shutdown()
        {
            if (m_stopped.exchange(true))
                return;

            m_sizeChangedRevoker.revoke();
            m_windowBoundsRevoker.revoke();
            m_dpiChangedRevoker.revoke();
            m_displayInvalidatedRevoker.revoke();
            m_pinnedRevoker.revoke();
            m_clickThroughRevoker.revoke();
            m_displayModeRevoker.revoke();

            if (m_stopEvent)
                ::SetEvent(m_stopEvent);
            if (m_worker.joinable())
                m_worker.join();
            if (m_aliveEvent)
            {
                ::CloseHandle(m_aliveEvent);
                m_aliveEvent = nullptr;
            }
            if (m_stopEvent)
            {
                ::CloseHandle(m_stopEvent);
                m_stopEvent = nullptr;
            }
        }

    private:
        struct DisplayMetrics
        {
            float dipW{ 1920.0f };
            float dipH{ 1080.0f };
            double scale{ 1.0 };
        };

        DisplayMetrics QueryDisplayMetrics() const
        {
            DisplayMetrics m{};
            try
            {
                auto disp = DisplayInformation::GetForCurrentView();
                double scale = disp.RawPixelsPerViewPixel();
                if (scale <= 0.0) scale = 1.0;
                m.scale = scale;
                m.dipW = static_cast<float>((std::max)(320.0, static_cast<double>(disp.ScreenWidthInRawPixels()) / scale));
                m.dipH = static_cast<float>((std::max)(240.0, static_cast<double>(disp.ScreenHeightInRawPixels()) / scale));
            }
            catch (...) {}
            return m;
        }

        void ApplyFpsAnchor(int32_t posIndex)
        {
            switch (posIndex)
            {
            case 1: // TopCenter
                m_fpsImage.HorizontalAlignment(HorizontalAlignment::Center);
                m_fpsImage.VerticalAlignment(VerticalAlignment::Top);
                break;
            case 2: // TopRight
                m_fpsImage.HorizontalAlignment(HorizontalAlignment::Right);
                m_fpsImage.VerticalAlignment(VerticalAlignment::Top);
                break;
            case 3: // BottomLeft
                m_fpsImage.HorizontalAlignment(HorizontalAlignment::Left);
                m_fpsImage.VerticalAlignment(VerticalAlignment::Bottom);
                break;
            case 4: // BottomCenter
                m_fpsImage.HorizontalAlignment(HorizontalAlignment::Center);
                m_fpsImage.VerticalAlignment(VerticalAlignment::Bottom);
                break;
            case 5: // BottomRight
                m_fpsImage.HorizontalAlignment(HorizontalAlignment::Right);
                m_fpsImage.VerticalAlignment(VerticalAlignment::Bottom);
                break;
            default: // 0 = TopLeft
                m_fpsImage.HorizontalAlignment(HorizontalAlignment::Left);
                m_fpsImage.VerticalAlignment(VerticalAlignment::Top);
                break;
            }
        }

        void UpdateCanvasAndReticleGeometry()
        {
            const auto dm = QueryDisplayMetrics();

            // Ajusta el Grid visible al área visible real (protege cambios 1920x1080 -> 1280x960 4:3
            // para que las 6 posiciones FPS nunca queden fuera de pantalla aunque el CoreWindow sea mayor).
            double coreW = 0.0;
            double coreH = 0.0;
            if (m_coreWindow)
            {
                try
                {
                    auto b = m_coreWindow.Bounds();
                    coreW = b.Width;
                    coreH = b.Height;
                }
                catch (...) {}
            }

            if (coreW >= 64.0 && coreH >= 64.0)
            {
                const double visibleW = (std::min)(coreW, static_cast<double>(dm.dipW));
                const double visibleH = (std::min)(coreH, static_cast<double>(dm.dipH));
                m_root.Width(visibleW);
                m_root.Height(visibleH);
            }

            // Compensa cualquier desplazamiento del marco de Game Bar respecto al centro real del monitor
            // usando `WindowBounds()` (coordenadas de pantalla) cuando está disponible y es válido.
            double compX = 0.0;
            double compY = 0.0;
            if (m_widget)
            {
                try
                {
                    auto wb = m_widget.WindowBounds();
                    if (wb.Width >= 200.0f && wb.Height >= 200.0f
                        && (wb.X > 0.5f || wb.Y > 0.5f)
                        && (wb.X + wb.Width) <= dm.dipW + 8.0f
                        && (wb.Y + wb.Height) <= dm.dipH + 8.0f)
                    {
                        const double dx = (static_cast<double>(dm.dipW) * 0.5) - (static_cast<double>(wb.X) + static_cast<double>(wb.Width) * 0.5);
                        const double dy = (static_cast<double>(dm.dipH) * 0.5) - (static_cast<double>(wb.Y) + static_cast<double>(wb.Height) * 0.5);
                        if (std::abs(dx) <= 120.0 && std::abs(dy) <= 120.0)
                        {
                            compX = dx;
                            compY = dy;
                        }
                    }
                }
                catch (...) {}
            }

            m_reticleTranslate.X(compX + static_cast<double>(m_reticleOffsetX) / dm.scale);
            m_reticleTranslate.Y(compY + static_cast<double>(m_reticleOffsetY) / dm.scale);
        }

        void LogCurrentState(wchar_t const* tag, float reqW, float reqH, bool resizedOk)
        {
            const auto dm = QueryDisplayMetrics();
            Rect wb{};
            Rect cb{};
            int mode = -1;
            int pinned = -1;
            int ct = -1;
            try
            {
                if (m_widget)
                {
                    wb = m_widget.WindowBounds();
                    mode = static_cast<int>(m_widget.GameBarDisplayMode());
                    pinned = m_widget.Pinned() ? 1 : 0;
                    ct = m_widget.ClickThroughEnabled() ? 1 : 0;
                }
                if (m_coreWindow)
                {
                    cb = m_coreWindow.Bounds();
                }
            }
            catch (...) {}

            wchar_t buf[512]{};
            std::swprintf(
                buf,
                512,
                L"tag=%ls disp=%.0fx%.0f(s=%.2f) req=%.0fx%.0f ok=%d core=%.0fx%.0f wb=(%.0f,%.0f,%.0f,%.0f) mode=%d pin=%d ct=%d visR=%d visF=%d\r\n",
                tag,
                dm.dipW, dm.dipH, dm.scale,
                reqW, reqH, resizedOk ? 1 : 0,
                cb.Width, cb.Height,
                wb.X, wb.Y, wb.Width, wb.Height,
                mode, pinned, ct,
                m_reticleVisible ? 1 : 0,
                m_fpsVisible ? 1 : 0);
            const bool isExpand = (std::wcscmp(tag, L"expand") == 0);
            if (!isExpand)
            {
                if (m_lastLoggedState == buf)
                    return;
                m_lastLoggedState = buf;
            }
            WriteWidgetStateSnapshot(
                isExpand ? L"widget_expand.log" : L"widget_state.log",
                buf);
        }

        // Expande el widget al MÁXIMO viewport simétrico que Xbox Game Bar acepta realmente
        // en esta resolución/DPI. Se ejecuta en `Foreground` (evitando Microsoft SDK Issue #48)
        // y nunca achica el widget de vuelta a 240x140.
        winrt::fire_and_forget ExpandToMaxViewportAsync(bool force)
        {
            auto self = shared_from_this();
            if (self->m_expanding.exchange(true))
                co_return;

            struct ResetFlag { std::atomic<bool>& f; ~ResetFlag() { f.store(false); } } reset{ self->m_expanding };

            if (!self->m_widget || self->m_stopped.load())
                co_return;

            const auto dm = self->QueryDisplayMetrics();
            const bool sameDisplay =
                std::abs(dm.dipW - self->m_lastExpandedDispW) < 4.0f
                && std::abs(dm.dipH - self->m_lastExpandedDispH) < 4.0f;

            double curW = 0.0;
            double curH = 0.0;
            if (self->m_coreWindow)
            {
                try
                {
                    auto b = self->m_coreWindow.Bounds();
                    curW = b.Width;
                    curH = b.Height;
                }
                catch (...) {}
            }
            const bool alreadyWide = (curW >= dm.dipW - 12.0) && (curH >= dm.dipH - 28.0);
            if (!force && sameDisplay && alreadyWide)
            {
                self->UpdateCanvasAndReticleGeometry();
                co_return;
            }

            // Búsqueda binaria independiente de ANCHO y ALTO para alcanzar al píxel exacto
            // el techo máximo físico que Xbox Game Bar acepta en esta resolución/DPI.
            auto tryResize = [&](float w, float h) -> Windows::Foundation::IAsyncOperation<bool> {
                return self->m_widget.TryResizeWindowAsync(Size{ (std::max)(320.0f, std::floor(w)), (std::max)(240.0f, std::floor(h)) });
            };

            const float safeH = (std::max)(240.0f, std::floor(dm.dipH * 0.72f));
            float loW = (std::max)(320.0f, std::floor(dm.dipW * 0.80f));
            float hiW = dm.dipW;
            float bestW = loW;

            try
            {
                if (co_await tryResize(hiW, safeH))
                {
                    bestW = hiW;
                }
                else
                {
                    for (int i = 0; i < 6 && (hiW - loW) >= 2.0f; ++i)
                    {
                        if (self->m_stopped.load()) co_return;
                        const float mid = std::floor((loW + hiW) * 0.5f);
                        if (co_await tryResize(mid, safeH))
                        {
                            bestW = mid;
                            loW = mid + 1.0f;
                        }
                        else
                        {
                            hiW = mid - 1.0f;
                        }
                    }
                }
            }
            catch (...) {}

            float loH = safeH;
            float hiH = dm.dipH;
            float bestH = safeH;

            try
            {
                if (co_await tryResize(bestW, hiH))
                {
                    bestH = hiH;
                }
                else
                {
                    for (int i = 0; i < 7 && (hiH - loH) >= 2.0f; ++i)
                    {
                        if (self->m_stopped.load()) co_return;
                        const float mid = std::floor((loH + hiH) * 0.5f);
                        if (co_await tryResize(bestW, mid))
                        {
                            bestH = mid;
                            loH = mid + 1.0f;
                        }
                        else
                        {
                            hiH = mid - 1.0f;
                        }
                    }
                }
            }
            catch (...) {}

            bool accepted = false;
            float acceptedW = bestW;
            float acceptedH = bestH;
            try
            {
                accepted = co_await tryResize(bestW, bestH);
            }
            catch (...) {}

            try
            {
                co_await self->m_widget.CenterWindowAsync();
            }
            catch (...) {}

            if (accepted)
            {
                self->m_lastExpandedDispW = dm.dipW;
                self->m_lastExpandedDispH = dm.dipH;
            }
            self->UpdateCanvasAndReticleGeometry();
            self->LogCurrentState(L"expand", acceptedW, acceptedH, accepted);
        }

        void SyncWindowPresentation(bool forceExpand)
        {
            if (!m_widget)
                return;

            try
            {
                const auto mode = m_widget.GameBarDisplayMode();
                const bool clickThrough = m_widget.ClickThroughEnabled();
                const bool anyVisible = m_reticleVisible || m_fpsVisible;

                if (m_coreWindow)
                {
                    if (mode == XboxGameBarDisplayMode::Foreground)
                    {
                        m_coreWindow.PointerCursor(CoreCursor(CoreCursorType::Arrow, 0));
                    }
                    else
                    {
                        m_coreWindow.PointerCursor(nullptr);
                    }
                }

                // Con Win+G abierto (`Foreground`):
                // Restaura y expande al máximo viewport AHORA (en Foreground sí actualiza el clipping
                // region de Game Bar sin disparar Issue #48). Nunca vuelve a achicar a 240x140.
                if (mode == XboxGameBarDisplayMode::Foreground)
                {
                    if (m_minimizedByHost)
                    {
                        m_minimizedByHost = false;
                        m_widget.RestoreAsync();
                    }
                    ExpandToMaxViewportAsync(forceExpand);
                    return;
                }

                // Con Win+G cerrado (`PinnedOnly`):
                // SEGURIDAD CRÍTICA: si el usuario olvidó activar Click-Through (Mouse), minimizamos
                // el widget de pantalla completa para que JAMÁS atrape ni un clic en el escritorio/juego.
                if (!clickThrough)
                {
                    if (m_widget.Pinned() && !m_minimizedByHost)
                    {
                        m_minimizedByHost = true;
                        m_widget.MinimizeAsync();
                    }
                    LogCurrentState(L"pinned_no_ct", 0.0f, 0.0f, false);
                    return;
                }

                // Con Click-Through activo: nunca minimizamos ni redimensionamos a ciegas en PinnedOnly;
                // mantenemos el viewport completo 100% transparente y click-through (0% bloqueo).
                if (m_minimizedByHost)
                {
                    m_minimizedByHost = false;
                    m_widget.RestoreAsync();
                }

                if (anyVisible)
                {
                    const auto dm = QueryDisplayMetrics();
                    const bool displayShrank =
                        m_lastExpandedDispW > 0.0f
                        && (dm.dipW < m_lastExpandedDispW - 8.0f || dm.dipH < m_lastExpandedDispH - 8.0f);
                    if (displayShrank)
                    {
                        // Si el juego cambió a 4:3 (1280x960), recentramos y ajustamos el Grid visible.
                        try { m_widget.CenterWindowAsync(); } catch (...) {}
                    }
                    UpdateCanvasAndReticleGeometry();
                }
                LogCurrentState(L"pinned_ct", 0.0f, 0.0f, true);
            }
            catch (...) {}
        }

        static void UpdateImageBitmap(
            Image& target,
            WriteableBitmap& cached,
            uint32_t& cachedW,
            uint32_t& cachedH,
            uint32_t w,
            uint32_t h,
            std::vector<uint8_t> const& pixels)
        {
            if (w == 0 || h == 0 || pixels.size() != static_cast<size_t>(w) * h * 4)
                return;

            // Reutiliza el mismo WriteableBitmap si el tamaño no cambió (0 alocaciones XAML a 20 Hz).
            if (!cached || cachedW != w || cachedH != h)
            {
                cached = WriteableBitmap(static_cast<int32_t>(w), static_cast<int32_t>(h));
                cachedW = w;
                cachedH = h;
                target.Source(cached);
            }
            auto buf = cached.PixelBuffer();
            std::memcpy(buf.data(), pixels.data(), pixels.size());
            cached.Invalidate();
        }

        void DispatchChannelFrame(bool isFps, SharedSurfaceHeader hdr, std::vector<uint8_t> pixels)
        {
            std::weak_ptr<UnifiedHudWidgetHost> weak = shared_from_this();
            m_dispatcher.RunAsync(CoreDispatcherPriority::High, [weak, isFps, hdr, pixels = std::move(pixels)]()
            {
                auto self = weak.lock();
                if (!self || self->m_stopped.load())
                    return;

                const bool prevAny = self->m_reticleVisible || self->m_fpsVisible;

                if (isFps)
                {
                    const bool visChanged = (self->m_fpsVisible != (hdr.visible != 0));
                    self->m_fpsVisible = (hdr.visible != 0);
                    if (self->m_lastFpsAnchor != hdr.offset_x)
                    {
                        self->m_lastFpsAnchor = hdr.offset_x;
                        self->ApplyFpsAnchor(hdr.offset_x);
                    }
                    if (visChanged)
                    {
                        self->m_fpsImage.Visibility(self->m_fpsVisible ? Visibility::Visible : Visibility::Collapsed);
                    }
                    UpdateImageBitmap(
                        self->m_fpsImage,
                        self->m_fpsBitmap,
                        self->m_fpsBitmapW,
                        self->m_fpsBitmapH,
                        hdr.width,
                        hdr.height,
                        pixels);
                }
                else
                {
                    const bool visChanged = (self->m_reticleVisible != (hdr.visible != 0));
                    const bool offChanged =
                        (self->m_reticleOffsetX != hdr.offset_x || self->m_reticleOffsetY != hdr.offset_y);
                    self->m_reticleVisible = (hdr.visible != 0);
                    self->m_reticleOffsetX = hdr.offset_x;
                    self->m_reticleOffsetY = hdr.offset_y;
                    if (visChanged)
                    {
                        self->m_reticleImage.Visibility(self->m_reticleVisible ? Visibility::Visible : Visibility::Collapsed);
                    }
                    if (visChanged || offChanged)
                    {
                        self->UpdateCanvasAndReticleGeometry();
                    }
                    UpdateImageBitmap(
                        self->m_reticleImage,
                        self->m_reticleBitmap,
                        self->m_reticleBitmapW,
                        self->m_reticleBitmapH,
                        hdr.width,
                        hdr.height,
                        pixels);
                }

                const bool curAny = self->m_reticleVisible || self->m_fpsVisible;
                if (prevAny != curAny)
                {
                    self->SyncWindowPresentation(!prevAny && curAny);
                }
            });
        }

        void WorkerLoop()
        {
            SharedChannel reticle{ L"Local\\ZeroCrosshair_GameBar_Surface_v1", L"Local\\ZeroCrosshair_GameBar_Update_v1" };
            SharedChannel fps{ L"Local\\ZeroCrosshair_GameBar_Fps_Surface_v1", L"Local\\ZeroCrosshair_GameBar_Fps_Update_v1" };

            auto pumpChannel = [&](SharedChannel& ch, bool isFps) {
                SharedSurfaceHeader hdr{};
                std::vector<uint8_t> pixels;
                if (ch.TryRead(hdr, pixels))
                {
                    DispatchChannelFrame(isFps, hdr, std::move(pixels));
                }
            };

            while (!m_stopped.load())
            {
                const bool wasReticle = reticle.IsConnected();
                const bool wasFps = fps.IsConnected();
                if (!wasReticle && reticle.TryConnect())
                {
                    pumpChannel(reticle, false);
                }
                if (!wasFps && fps.TryConnect())
                {
                    pumpChannel(fps, true);
                }

                HANDLE waitHandles[3]{ m_stopEvent, nullptr, nullptr };
                DWORD count = 1;
                DWORD reticleIdx = 0;
                DWORD fpsIdx = 0;
                if (reticle.IsConnected())
                {
                    reticleIdx = count;
                    waitHandles[count++] = reticle.hUpdate;
                }
                if (fps.IsConnected())
                {
                    fpsIdx = count;
                    waitHandles[count++] = fps.hUpdate;
                }

                // 0.0% CPU en reposo: espera bloqueado en WaitForMultipleObjects(INFINITE).
                const DWORD timeout = reticle.IsConnected() ? INFINITE : 500;
                const DWORD res = ::WaitForMultipleObjects(count, waitHandles, FALSE, timeout);
                if (res == WAIT_OBJECT_0 || res == WAIT_FAILED)
                {
                    break;
                }
                if (reticleIdx > 0 && res == WAIT_OBJECT_0 + reticleIdx)
                {
                    pumpChannel(reticle, false);
                    if (!fps.IsConnected() && fps.TryConnect())
                    {
                        pumpChannel(fps, true);
                    }
                }
                else if (fpsIdx > 0 && res == WAIT_OBJECT_0 + fpsIdx)
                {
                    pumpChannel(fps, true);
                }
            }
        }

        XboxGameBarWidget m_widget{ nullptr };
        CoreDispatcher m_dispatcher{ nullptr };
        CoreWindow m_coreWindow{ nullptr };
        bool m_reticleVisible{ false };
        bool m_fpsVisible{ false };
        bool m_minimizedByHost{ false };
        int32_t m_reticleOffsetX{ 0 };
        int32_t m_reticleOffsetY{ 0 };
        int32_t m_lastFpsAnchor{ -1 };
        float m_lastExpandedDispW{ 0.0f };
        float m_lastExpandedDispH{ 0.0f };
        std::wstring m_lastLoggedState;
        std::atomic<bool> m_expanding{ false };
        Grid m_root;
        Image m_reticleImage;
        Image m_fpsImage;
        WriteableBitmap m_reticleBitmap{ nullptr };
        uint32_t m_reticleBitmapW{ 0 };
        uint32_t m_reticleBitmapH{ 0 };
        WriteableBitmap m_fpsBitmap{ nullptr };
        uint32_t m_fpsBitmapW{ 0 };
        uint32_t m_fpsBitmapH{ 0 };
        TranslateTransform m_reticleTranslate;
        CoreWindow::SizeChanged_revoker m_sizeChangedRevoker;
        XboxGameBarWidget::WindowBoundsChanged_revoker m_windowBoundsRevoker;
        DisplayInformation::DpiChanged_revoker m_dpiChangedRevoker;
        DisplayInformation::DisplayContentsInvalidated_revoker m_displayInvalidatedRevoker;
        XboxGameBarWidget::PinnedChanged_revoker m_pinnedRevoker;
        XboxGameBarWidget::ClickThroughEnabledChanged_revoker m_clickThroughRevoker;
        XboxGameBarWidget::GameBarDisplayModeChanged_revoker m_displayModeRevoker;
        HANDLE m_aliveEvent{ nullptr };
        HANDLE m_stopEvent{ nullptr };
        std::atomic<bool> m_stopped{ false };
        std::thread m_worker;
    };

    struct App : ApplicationT<App>
    {
        void OnActivated(IActivatedEventArgs const& e)
        {
            try
            {
                if (e.Kind() == ActivationKind::Protocol)
                {
                    auto protocolArgs = e.try_as<IProtocolActivatedEventArgs>();
                    if (protocolArgs)
                    {
                        const wchar_t* scheme = protocolArgs.Uri().SchemeName().c_str();
                        if (scheme && ::wcsstr(scheme, L"ms-gamebarwidget") != nullptr)
                        {
                            auto widgetArgs = e.try_as<XboxGameBarWidgetActivatedEventArgs>();
                            if (widgetArgs)
                            {
                                if (!widgetArgs.IsLaunchActivation())
                                {
                                    return;
                                }

                                Frame rootFrame;
                                Window current = Window::Current();
                                current.Content(rootFrame);

                                auto widget = XboxGameBarWidget(widgetArgs, current.CoreWindow(), rootFrame);
                                auto host = std::make_shared<UnifiedHudWidgetHost>(
                                    widget,
                                    current.Dispatcher(),
                                    current.CoreWindow());
                                m_hudHost = host;

                                Page page;
                                page.Background(SolidColorBrush(Windows::UI::Colors::Transparent()));
                                page.Content(host->Root());
                                rootFrame.Content(page);

                                current.Closed([host](auto&&, auto&&) {
                                    host->Shutdown();
                                });
                                current.Activate();
                                host->Start();
                            }
                        }
                    }
                }
            }
            catch (winrt::hresult_error const& ex)
            {
                WriteWidgetDiag(L"OnActivated", ex.code().value, ex.message().c_str());
            }
            catch (...)
            {
                WriteWidgetDiag(L"OnActivated", E_FAIL, L"unknown C++ exception");
            }
        }

    private:
        std::shared_ptr<UnifiedHudWidgetHost> m_hudHost;
    };
}

int WINAPI wWinMain(HINSTANCE, HINSTANCE, PWSTR, int)
{
    // UWP XAML Application::Start requiere MTA (NO single_threaded, que lanza RPC_E_CHANGED_MODE).
    winrt::init_apartment();
    try
    {
        Application::Start([](auto&&) { winrt::make<App>(); });
    }
    catch (winrt::hresult_error const& ex)
    {
        WriteWidgetDiag(L"wWinMain", ex.code().value, ex.message().c_str());
    }
    return 0;
}
