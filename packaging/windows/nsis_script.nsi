; CaCrRemote Windows installer (Tauri desktop build).
!addincludedir "${__FILEDIR__}"
!addplugindir /x86-unicode "${__FILEDIR__}"
!define /ifndef TARGET_ARCH x64
!define /ifndef APP_BUILD_DIR "../../build/rust-target/release"
!define /ifndef RESOURCE_DIR "../resources"

!define PRODUCT_NAME "CaCrRemote"
!define PRODUCT_VERSION "${VERSION}"
!define PRODUCT_VERSION_NUMERIC "${VERSION_NUMERIC}"
!define PRODUCT_PUBLISHER "CaCrRemote"
!define PRODUCT_WEB_SITE "https://github.com/cacr92/CaCrRemote/"
!define APP_NAME "CaCrRemote"
!define PRODUCT_SERVICE_NAME "CaCrRemoteService"
!define UNINSTALL_REG_KEY "CaCrRemote"

!define MUI_ICON "${__FILEDIR__}/cacrremote.ico"

SetCompressor /FINAL lzma
RequestExecutionLevel admin

!include "MUI.nsh"
!include "nsDialogs.nsh"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TEXT "安装程序将安装 CaCrRemote，并准备 Amyuni 虚拟显示驱动和 VB-Audio 的 VB-CABLE 虚拟声卡。已有驱动将直接复用。$\r$\n$\r$\nVB-CABLE 是捐赠软件，欢迎在 www.vb-cable.com 支持作者或购买许可。"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES

!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "Run ${PRODUCT_NAME}"
!define MUI_FINISHPAGE_RUN_FUNCTION LaunchApp
!define MUI_FINISHPAGE_NOREBOOTSUPPORT

!insertmacro MUI_PAGE_FINISH
UninstPage custom un.DataPage un.LeaveDataPage
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_RESERVEFILE_INSTALLOPTIONS

!include "LogicLib.nsh"
!include "WinVer.nsh"
!include "x64.nsh"
!include "FileFunc.nsh"
Var UpdateMode
Var DriverSetupResult
Var PurgeCheckbox
Var PurgeLocalData

Function .onInit
    ${IfNot} ${AtLeastWin10}
        MessageBox MB_ICONSTOP|MB_OK "CaCrRemote 需要 Windows 10 或更高版本。" /SD IDOK
        SetErrorLevel 1
        Abort
    ${EndIf}
    !if "${TARGET_ARCH}" == "x64"
        ${IfNot} ${RunningX64}
            MessageBox MB_ICONSTOP|MB_OK "For 32-bit Windows, use the CaCrRemote x86 installer." /SD IDOK
            SetErrorLevel 1
            Abort
        ${EndIf}
    !endif
    ${GetParameters} $0
    ClearErrors
    ${GetOptions} $0 "/CACRREMOTE_UPDATE" $1
    StrCpy $UpdateMode 0
    ${IfNot} ${Errors}
        StrCpy $UpdateMode 1
    ${EndIf}
FunctionEnd

Name "${PRODUCT_NAME} ${PRODUCT_VERSION}"
OutFile "cacrremote-win-${TARGET_ARCH}-${PRODUCT_VERSION}.exe"
VIProductVersion "${PRODUCT_VERSION_NUMERIC}"
VIAddVersionKey /LANG=2052 "CompanyName" "CaCrRemote"
VIAddVersionKey /LANG=2052 "FileDescription" "CaCrRemote Installer"
VIAddVersionKey /LANG=2052 "FileVersion" "${PRODUCT_VERSION}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "Copyright (C) CaCrRemote contributors"
VIAddVersionKey /LANG=2052 "OriginalFilename" "cacrremote-win-${TARGET_ARCH}-${PRODUCT_VERSION}.exe"
VIAddVersionKey /LANG=2052 "ProductName" "${PRODUCT_NAME}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${PRODUCT_VERSION}"
!if "${TARGET_ARCH}" == "x64"
    InstallDir "$PROGRAMFILES64\CaCrRemote"
!else
    InstallDir "$PROGRAMFILES\CaCrRemote"
!endif
InstallDirRegKey HKCU "Software\${PRODUCT_NAME}" "InstallDir"
ShowInstDetails show

Section "MainSection"
    ; The updater has already coordinated shutdown. Never kill unrelated
    ; instances by name during an unattended upgrade.
    ${If} $UpdateMode = 1
        Goto installApp
    ${EndIf}
    StrCpy $1 "CaCrRemote.exe"

    nsProcess::_FindProcess "$1"
    Pop $R0
    ${If} $R0 = 0
        MessageBox MB_ICONQUESTION|MB_YESNO "CaCrRemote is running. Do you want to close it and continue the installation?" IDYES closeApp IDNO cancelInstall
    ${Else}
        Goto installApp
    ${EndIf}

closeApp:
    nsProcess::_KillProcess "$1"
    Pop $R0
    Sleep 500
    Goto installApp

cancelInstall:
    SetDetailsPrint both
    MessageBox MB_ICONEXCLAMATION|MB_OK "Installation has been aborted."
    Abort

installApp:
    Call StopInstalledService
    SetOutPath "$INSTDIR"
    SetOverwrite on

    File /oname=CaCrRemote.exe "${APP_BUILD_DIR}/CaCrRemote.exe"
    File /oname=minirtc.dll "${APP_BUILD_DIR}/minirtc.dll"
    ; Amyuni usbmmidd_v2 virtual display driver for headless hosts.
    SetOutPath "$INSTDIR\usbmmidd_v2"
    File /r "${RESOURCE_DIR}/usbmmidd_v2/*.*"
    SetOutPath "$INSTDIR"
    File "/oname=VBCABLE_Driver_Pack46.zip" "${RESOURCE_DIR}/VBCABLE_Driver_Pack46.zip"
    File "/oname=install_vb_cable.ps1" "${RESOURCE_DIR}/install_vb_cable.ps1"

    Call PrepareBundledDrivers
    Call RegisterInstalledService

    WriteUninstaller "$INSTDIR\uninstall.exe"

    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}" "DisplayName" "${PRODUCT_NAME}"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}" "UninstallString" "$INSTDIR\uninstall.exe"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}" "DisplayVersion" "${PRODUCT_VERSION}"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}" "Publisher" "${PRODUCT_PUBLISHER}"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}" "URLInfoAbout" "${PRODUCT_WEB_SITE}"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}" "DisplayIcon" "$INSTDIR\CaCrRemote.exe"
    WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}" "NoModify" 1
    WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}" "NoRepair" 1
    WriteRegStr HKCU "Software\${PRODUCT_NAME}" "InstallDir" "$INSTDIR"
SectionEnd

Section -AdditionalIcons
    CreateShortCut "$DESKTOP\${PRODUCT_NAME}.lnk" "$INSTDIR\CaCrRemote.exe" "" "$INSTDIR\CaCrRemote.exe"
    CreateShortCut "$SMPROGRAMS\${PRODUCT_NAME}.lnk" "$INSTDIR\CaCrRemote.exe" "" "$INSTDIR\CaCrRemote.exe"
SectionEnd

Section "Uninstall"
    StrCpy $1 "CaCrRemote.exe"

    nsProcess::_FindProcess "$1"
    Pop $R0
    ${If} $R0 = 0
        MessageBox MB_ICONQUESTION|MB_YESNO "CaCrRemote is running. Do you want to close it and uninstall?" IDYES closeApp IDNO cancelUninstall
    ${Else}
        Goto uninstallApp
    ${EndIf}

closeApp:
    nsProcess::_KillProcess "$1"
    Pop $R0
    Sleep 500
    Goto uninstallApp

cancelUninstall:
    SetDetailsPrint both
    MessageBox MB_ICONEXCLAMATION|MB_OK "Uninstallation has been aborted."
    Abort

uninstallApp:
    Call un.UnregisterInstalledService
    Call un.RemoveUsbmmiddDriver

    ${If} $PurgeLocalData == ${BST_CHECKED}
        ; The desktop keeps its settings, identity and trusted devices in
        ; %APPDATA%\CaCrRemote and its cache/logs in %LOCALAPPDATA%\CaCrRemote.
        RMDir /r "$APPDATA\${PRODUCT_NAME}"
        RMDir /r "$LOCALAPPDATA\${PRODUCT_NAME}"
        ${If} ${FileExists} "$APPDATA\${PRODUCT_NAME}\*.*"
        ${OrIf} ${FileExists} "$LOCALAPPDATA\${PRODUCT_NAME}\*.*"
            MessageBox MB_ICONSTOP|MB_OK "未能清除全部 CaCrRemote 数据。请关闭占用这些文件的程序，然后重新运行卸载。" /SD IDOK
            SetErrorLevel 1
            Quit
        ${EndIf}
    ${EndIf}

    Delete "$INSTDIR\CaCrRemote.exe"
    Delete "$INSTDIR\minirtc.dll"
    Delete "$INSTDIR\uninstall.exe"
    Delete "$INSTDIR\VBCABLE_Driver_Pack46.zip"
    Delete "$INSTDIR\install_vb_cable.ps1"

    SetOutPath "$TEMP"
    RMDir /r "$INSTDIR"

    Delete "$DESKTOP\${PRODUCT_NAME}.lnk"
    Delete "$SMPROGRAMS\${PRODUCT_NAME}.lnk"

    DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_REG_KEY}"
    DeleteRegKey HKCU "Software\${PRODUCT_NAME}"
SectionEnd

; ------ Functions ------
!macro PrepareDriver name argument
    DetailPrint "正在准备 ${name}"
    ClearErrors
    ExecWait '"$INSTDIR\CaCrRemote.exe" ${argument}' $0
    ${If} ${Errors}
        StrCpy $0 1603
    ${EndIf}
    ${If} $0 = 3010
        DetailPrint "${name} 驱动已安装，等待 Windows 完成设备初始化（3010）。"
        ${If} $DriverSetupResult = 0
            StrCpy $DriverSetupResult 3010
        ${EndIf}
    ${ElseIf} $0 = 3017
        ${If} $DriverSetupResult != 1603
            StrCpy $DriverSetupResult 3017
        ${EndIf}
        DetailPrint "${name} 旧驱动尚未完成卸载，本次已暂缓安装（3017）。"
    ${ElseIf} $0 != 0
        StrCpy $DriverSetupResult 1603
        DetailPrint "${name} 驱动准备失败，错误码 $0。"
        MessageBox MB_ICONEXCLAMATION|MB_OK "${name} 驱动准备失败（错误码 $0）。CaCrRemote 将继续安装。可以重新运行安装包重试。" /SD IDOK
    ${Else}
        DetailPrint "${name} 驱动已安装。"
    ${EndIf}
!macroend

Function PrepareBundledDrivers
    StrCpy $DriverSetupResult 0
    !insertmacro PrepareDriver "Amyuni 虚拟显示" "--install-display-driver"
    !insertmacro PrepareDriver "VB-CABLE" "--install-audio-driver"
FunctionEnd

Function .onInstSuccess
    ${If} $UpdateMode = 0
        IfSilent 0 +2
        SetErrorLevel $DriverSetupResult
    ${EndIf}
FunctionEnd

Function un.DataPage
    !insertmacro MUI_HEADER_TEXT "卸载 CaCrRemote" "默认保留本地数据，供重新安装时使用。"
    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
        Abort
    ${EndIf}
    ${NSD_CreateCheckbox} 0 4u 100% 14u "同时删除 CaCrRemote 本地数据"
    Pop $PurgeCheckbox
    ${NSD_CreateLabel} 12u 23u 94% 42u "删除本机设备 ID、保存的密码、可信设备、当前用户的设置和连接记录，以及应用日志。删除后无法恢复。"
    Pop $0
    nsDialogs::Show
FunctionEnd

Function un.LeaveDataPage
    ${NSD_GetState} $PurgeCheckbox $PurgeLocalData
FunctionEnd

Function StopInstalledService
    IfFileExists "$INSTDIR\CaCrRemote.exe" 0 stop_service_with_sc

    DetailPrint "正在停止已有的 CaCrRemote 服务"
    ExecWait '"$INSTDIR\CaCrRemote.exe" --service-stop' $0
    ${If} $0 = 0
        Return
    ${EndIf}

stop_service_with_sc:
    DetailPrint "正在通过服务管理器停止 CaCrRemote 服务"
    ExecWait '"$SYSDIR\sc.exe" stop ${PRODUCT_SERVICE_NAME}' $0
    ${If} $0 = 0
        Sleep 2000
        Return
    ${EndIf}
    ${If} $0 = 1060 ; service does not exist
    ${OrIf} $0 = 1062 ; service not started
        Return
    ${EndIf}
    MessageBox MB_ICONSTOP|MB_OK "无法停止 CaCrRemote 服务（sc.exe 退出码 $0）。安装已中止。" /SD IDOK
    Abort
FunctionEnd

Function RegisterInstalledService
    DetailPrint "正在注册 CaCrRemote 服务"
    ExecWait '"$INSTDIR\CaCrRemote.exe" --service-install' $0
    ${If} $0 != 0
        MessageBox MB_ICONSTOP|MB_OK "无法注册 CaCrRemote 服务。安装已中止。" /SD IDOK
        Abort
    ${EndIf}

    ; Preserve an existing unattended opt-in and resume it after upgrades.
    ; The x64 app writes the 64-bit registry view; the x86 app stays in the
    ; installer's native 32-bit view.
    !if "${TARGET_ARCH}" == "x64"
        ${If} ${RunningX64}
            SetRegView 64
        ${EndIf}
    !endif
    ReadRegDWORD $1 HKLM "Software\CaCrRemote\Unattended" "Enabled"
    !if "${TARGET_ARCH}" == "x64"
        ${If} ${RunningX64}
            SetRegView 32
        ${EndIf}
    !endif
    ${If} $1 = 1
        ExecWait '"$INSTDIR\CaCrRemote.exe" --service-start' $0
        ${If} $0 != 0
            MessageBox MB_ICONEXCLAMATION|MB_OK "无法重新启动无人值守主机。请以管理员身份运行 CaCrRemote.exe --service-start。" /SD IDOK
        ${EndIf}
    ${EndIf}
    DetailPrint "CaCrRemote 服务已注册"
FunctionEnd

Function un.UnregisterInstalledService
    ; Disarm unattended startup even when removal falls back to sc.exe.
    !if "${TARGET_ARCH}" == "x64"
        ${If} ${RunningX64}
            SetRegView 64
        ${EndIf}
    !endif
    DeleteRegKey HKLM "Software\CaCrRemote\Unattended"
    !if "${TARGET_ARCH}" == "x64"
        ${If} ${RunningX64}
            SetRegView 32
        ${EndIf}
    !endif

    IfFileExists "$INSTDIR\CaCrRemote.exe" 0 unregister_service_with_sc
    DetailPrint "正在停止 CaCrRemote 服务"
    ExecWait '"$INSTDIR\CaCrRemote.exe" --service-stop' $0
    ${If} $0 = 0
        DetailPrint "正在移除 CaCrRemote 服务"
        ExecWait '"$INSTDIR\CaCrRemote.exe" --service-uninstall' $0
        ${If} $0 = 0
            Return
        ${EndIf}
    ${EndIf}

unregister_service_with_sc:
    DetailPrint "正在通过服务管理器移除 CaCrRemote 服务"
    ExecWait '"$SYSDIR\sc.exe" stop ${PRODUCT_SERVICE_NAME}' $0
    ${If} $0 != 0
    ${AndIf} $0 != 1060
    ${AndIf} $0 != 1062
        MessageBox MB_ICONSTOP|MB_OK "无法停止 CaCrRemote 服务（sc.exe 退出码 $0）。卸载已中止。" /SD IDOK
        Abort
    ${EndIf}
    Sleep 1500

    ExecWait '"$SYSDIR\sc.exe" delete ${PRODUCT_SERVICE_NAME}' $0
    ${If} $0 != 0
    ${AndIf} $0 != 1060
        MessageBox MB_ICONSTOP|MB_OK "无法删除 CaCrRemote 服务（sc.exe 退出码 $0）。卸载已中止。" /SD IDOK
        Abort
    ${EndIf}
FunctionEnd

Function LaunchApp
    ${If} $UpdateMode = 1
        Return
    ${EndIf}
    Exec "$INSTDIR\CaCrRemote.exe"
FunctionEnd

Function .onInstFailed
    SetErrorLevel 1
FunctionEnd

; The installer records HKLM\SOFTWARE\CaCrRemote\UsbmmiddDriverInstalled in the
; 64-bit registry view. Only a driver CaCrRemote installed is removed here; one
; set up by the user for other software stays. The native driver installer
; resolves usbmmIdd.dll relative to the working directory, so run it from the
; driver folder. Failures are logged, not fatal.
Function un.RemoveUsbmmiddDriver
    ${If} ${RunningX64}
        StrCpy $3 "$INSTDIR\usbmmidd_v2\deviceinstaller64.exe"
        SetRegView 64
    ${Else}
        StrCpy $3 "$INSTDIR\usbmmidd_v2\deviceinstaller.exe"
    ${EndIf}
    ClearErrors
    ReadRegDWORD $0 HKLM "Software\${PRODUCT_NAME}" "UsbmmiddDriverInstalled"
    ${If} ${Errors}
        Goto done
    ${EndIf}

    ; 1 = installed by CaCrRemote, 2 = removal attempted or pending.
    ${If} $0 == 1
        ClearErrors
        WriteRegDWORD HKLM "Software\${PRODUCT_NAME}" "UsbmmiddDriverInstalled" 2
        ${If} ${Errors}
            DetailPrint "Could not record pending usbmmidd removal; leaving the driver untouched"
            Goto done
        ${EndIf}
    ${ElseIf} $0 != 2
        Goto done
    ${EndIf}

    IfFileExists "$3" 0 done
    SetOutPath "$INSTDIR\usbmmidd_v2"
    ${If} $0 == 2
        Goto confirm_absence
    ${EndIf}

    DetailPrint "Removing the usbmmidd virtual display driver installed by CaCrRemote"
    StrCpy $1 0
unplug_loop:
    nsExec::ExecToLog '"$3" enableidd 0'
    Pop $2
    IntOp $1 $1 + 1
    ${If} $2 = 0
    ${AndIf} $1 < 4
        Goto unplug_loop
    ${EndIf}
    nsExec::ExecToLog '"$3" stop usbmmidd'
    Pop $2
    nsExec::ExecToLog '"$3" remove usbmmidd'
    Pop $2
    ${If} $2 = 1
        DetailPrint "usbmmidd driver removal requires a restart; keeping its installation marker"
        Goto leave_driver_dir
    ${ElseIf} $2 != 0
        DetailPrint "usbmmidd driver removal returned $2; keeping its installation marker. Remove 'USB Mobile Monitor Virtual Display' from Device Manager if it remains"
        Goto leave_driver_dir
    ${EndIf}

confirm_absence:
    nsExec::ExecToStack '"$3" findall usbmmidd'
    Pop $2
    Pop $4
    ${If} $2 != 0
    ${OrIf} $4 S!= "No matching devices found.$\r$\n"
        DetailPrint "Could not confirm usbmmidd removal (query returned $2); keeping its installation marker"
        DetailPrint "$4"
        Goto leave_driver_dir
    ${EndIf}

    DeleteRegValue HKLM "Software\${PRODUCT_NAME}" "UsbmmiddDriverInstalled"
    DeleteRegKey /ifempty HKLM "Software\${PRODUCT_NAME}"

leave_driver_dir:
    SetOutPath "$TEMP"
done:
    SetRegView 32
FunctionEnd
