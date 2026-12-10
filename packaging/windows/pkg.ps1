param(
  [Parameter(Mandatory = $true)]
  [string]$Version,
  [ValidateSet("x64", "x86")]
  [string]$Arch = "x64",
  [switch]$Portable,
  [string]$ReleaseDir = ""
)

$ErrorActionPreference = "Stop"

function Normalize-AppVersion {
  param(
    [Parameter(Mandatory = $true)]
    [string]$InputVersion
  )

  $prefix = ""
  $body = $InputVersion

  if ($body.StartsWith("v")) {
    $prefix = "v"
    $body = $body.Substring(1)
  }

  if ($body -match '^([0-9]+(\.[0-9]+){1,3})-([0-9]{8})-([0-9]+)$') {
    return "${prefix}$($Matches[1])-$($Matches[4])-$($Matches[3])"
  }

  return $InputVersion
}

function Convert-To-WindowsVersion {
  param(
    [Parameter(Mandatory = $true)]
    [string]$InputVersion
  )

  $body = $InputVersion -replace '^v', ''
  $baseMatch = [regex]::Match($body, '^[0-9]+(?:\.[0-9]+){0,3}')
  if (!$baseMatch.Success) {
    return "0.0.0.0"
  }

  $parts = [System.Collections.Generic.List[int]]::new()
  foreach ($part in $baseMatch.Value.Split('.')) {
    $value = [int]$part
    if ($value -gt 65535) {
      $value = 0
    }
    $parts.Add($value)
  }
  while ($parts.Count -lt 4) {
    $parts.Add(0)
  }

  return ($parts -join '.')
}

$normalizedVersion = Normalize-AppVersion -InputVersion $Version
$windowsVersion = Convert-To-WindowsVersion -InputVersion $normalizedVersion
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $scriptDir "..\..")).Path
$Arch = $Arch.ToLowerInvariant()
if (!$ReleaseDir) {
  $ReleaseDir = Join-Path $projectRoot "build\rust-target\release"
}
$releaseDir = (Resolve-Path -LiteralPath $ReleaseDir).Path

$application = Get-Item -LiteralPath (Join-Path $releaseDir "CaCrRemote.exe")
$runtimeLibrary = Join-Path $releaseDir "minirtc.dll"
if (!(Test-Path -LiteralPath $runtimeLibrary -PathType Leaf)) {
  throw "Missing MiniRTC runtime library: $runtimeLibrary"
}

# The installer and the portable archive both carry the checked-in driver
# packages; only Amyuni's driver ships x86 and x64 binaries side by side.
$resources = Join-Path $projectRoot "packaging\windows\resources"
$driverDir = Join-Path $resources "usbmmidd_v2"
$vbCable = Join-Path $resources "VBCABLE_Driver_Pack46.zip"
$vbScript = Join-Path $resources "install_vb_cable.ps1"
foreach ($file in @("deviceinstaller.exe", "deviceinstaller64.exe", "Win32\usbmmIdd.dll",
    "x64\usbmmIdd.dll", "usbmmIdd.inf")) {
  if (!(Test-Path -LiteralPath (Join-Path $driverDir $file) -PathType Leaf)) {
    throw "Missing virtual display driver file: $driverDir\$file"
  }
}
if (!(Test-Path -LiteralPath $vbCable -PathType Leaf)) { throw "Missing VB-CABLE driver package: $vbCable" }

$expectedMachine = if ($Arch -eq "x86") { 0x014c } else { 0x8664 }
$reader = [System.IO.BinaryReader]::new([System.IO.File]::OpenRead($application.FullName))
try {
  $reader.BaseStream.Position = 0x3c
  $reader.BaseStream.Position = $reader.ReadInt32()
  if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne $expectedMachine) {
    throw "Expected a Windows $Arch binary: $($application.FullName)"
  }
} finally {
  $reader.Dispose()
}

if ($Portable) {
  $payload = @($application.FullName, $runtimeLibrary, $driverDir, $vbCable, $vbScript)
  $archive = Join-Path $scriptDir "cacrremote-win-$Arch-portable-$normalizedVersion.zip"
  $temporary = Join-Path $scriptDir ("portable-" + [guid]::NewGuid() + ".zip")
  try {
    Compress-Archive -LiteralPath $payload -DestinationPath $temporary
    Move-Item -LiteralPath $temporary -Destination $archive -Force
  } finally {
    if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary }
  }
  return
}

Push-Location $scriptDir
try {
  & makensis "/DVERSION=$normalizedVersion" "/DVERSION_NUMERIC=$windowsVersion" `
    "/DTARGET_ARCH=$Arch" "/DAPP_BUILD_DIR=$releaseDir" "/DRESOURCE_DIR=$resources" "nsis_script.nsi"
  if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
  }
} finally {
  Pop-Location
}
