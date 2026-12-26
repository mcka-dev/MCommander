# Total Commander Plugin SDKs

The preparation script downloads the English SDK documentation and samples from Christian Ghisler's plugin catalog. The links to local documentation and samples become available after extraction. [Official Total Commander plugin catalog](https://www.ghisler.com/plugins.htm)

| Interface | Documentation | References for MCommander | Samples |
| --- | --- | --- | --- |
| WFX, file systems | [2.1 SE](fsplugin/contents.htm) · [CHM](fsplugin.chm) | [FsInit](fsplugin/fsinit.htm), [WIN32_FIND_DATA](fsplugin/win32_find_data.htm), [FsExecuteFile](fsplugin/fsexecutefile.htm), [RequestProc](fsplugin/requestproc.htm), [LogProc](fsplugin/logproc.htm), [FsDisconnect](fsplugin/fsdisconnect.htm), [FsExtractCustomIcon](fsplugin/fsextractcustomicon.htm) | [Drives](../../inspiration/totalcmd-plugins/sampleplugin/fsplugin.cpp), [Secure FTP](../../inspiration/totalcmd-plugins/sftpplug_src/sftpplug.cpp) |
| WLX, Lister | [2.13](listplugin/contents.htm) · [CHM](listplugin.chm) | [ListGetDetectString](listplugin/listgetdetectstring.htm), [ListLoad](listplugin/listload.htm), [ListCloseWindow](listplugin/listclosewindow.htm) | [ListPlug](../../inspiration/totalcmd-plugins/listplugsample/listplug.cpp) |
| WDX, content fields | [2.12](contentplugin/contents.htm) · [CHM](contentplugin.chm) | [ContentGetSupportedField](contentplugin/contentgetsupportedfield.htm), [ContentGetValue](contentplugin/contentgetvalue.htm) | [FileSys](../../inspiration/totalcmd-plugins/wdx_filesys_src/filesys.cpp) |
| WCX, packers | [2.21 SE](pkplugin/table_of_contents.htm) · [CHM](pkplugin.chm) | [GetPackerCaps](pkplugin/getpackercaps.htm), [OpenArchive](pkplugin/openarchive.htm), [ReadHeaderEx](pkplugin/readheaderex.htm) | [DiskDir](../../inspiration/totalcmd-plugins/diskdir_src/diskdir.dpr) |

Run this command from the repository root to search the extracted documentation.

```powershell
rg --no-ignore -ni -F 'MSGTYPE_CONNECT' docs/totalcmd-plugins -g '*.htm'
```

## Setup and tests

The SDK files and samples are local development assets. The repository provides this guide, the archive URLs and SHA-256 checksums, the preparation script, and the integration tests. [Package list](packages.txt) · [Preparation script](../../scripts/prepare-tc-plugins.ps1) · [Integration tests](../../src/plugins/official_tests.rs)

Extraction requires PowerShell 7 and 7-Zip. Building the samples also requires Visual Studio or Build Tools with MSVC x64 and the Windows SDK. Run the commands from the repository root. `-Download` fetches missing archives. Once the archives are present, run with `-Build` to rebuild offline. With no switches, the script verifies checksums and extracts the local archives again. Re-extraction can overwrite edits to extracted files.

```powershell
./scripts/prepare-tc-plugins.ps1 -Download -Build
cargo test --locked official_tests -- --ignored --test-threads=1
```

The script places the four test modules in `target/tc-plugins`. The tests load those modules directly and can run on a machine without Total Commander installed.

- **Drives** covers drive enumeration, directory icons, missing timestamps, and file names and sizes in a directory with a Unicode name. The script adjusts handle casts and the resource include for x64. The test build identifies itself as `MC Test Drives` under the sample's terms. [Drives ReadMe](../../inspiration/totalcmd-plugins/sampleplugin/ReadMe.txt)
- **ListPlug** covers automatic selection by extension and C++ content, line numbering in RichEdit, and closing the plugin window. The script adjusts a pointer cast and an elapsed-time calculation for modern MSVC. The sample's terms permit reuse in your own plugins. [ListPlug ReadMe](../../inspiration/totalcmd-plugins/listplugsample/ReadMe.txt)
- **FileSys** covers Unicode file names and file sizes retrieved through WDX. The author released the sample into the public domain. [FileSys ReadMe](../../inspiration/totalcmd-plugins/wdx_filesys_src/ReadMe.txt)
- **DiskDir** covers loading the x64 WCX module, checking required exports, and reading the archive creation and multi-file capability flags. Coverage is limited to interface checks because this sample exposes an ANSI archive API.

The tests use the author's prebuilt x64 modules for FileSys and DiskDir. The script extracts the Secure FTP and DiskDir sources for reference. Permission to incorporate their code into MCommander has yet to be verified.

## Secure FTP

A separate integration test loads `%ProgramFiles%\totalcmd\plugins\wfx\sftpplug\sftpplug.wfx64` and uses temporary INI files and an SFTP server on `127.0.0.1`. It checks profile listing, the F7 help file, the password prompt, icon visibility during login, icon changes, return to the profile list, and disconnection. It also checks that the Quick Connection dialog is centered over the host window and cancels it before entering any data. [Secure FTP integration test](../../src/plugins/filesystem.rs#L230)

```powershell
cargo test --locked installed_sftp_wfx -- --ignored --test-threads=1
```

Secure FTP's `FsDeleteFileW` rejects paths shorter than three characters. A profile named `1` produces the path `\1`. MCommander delegates profile deletion to the plugin and respects its result. [Secure FTP source](../../inspiration/totalcmd-plugins/sftpplug_src/sftpplug.cpp#L825)
