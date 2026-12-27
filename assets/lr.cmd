@echo off
setlocal EnableExtensions EnableDelayedExpansion
set "LR_CMDLINE=!cmdcmdline!"
set "LR_FULL="
if not "!LR_CMDLINE:\lr.cmd=!"=="!LR_CMDLINE!" set "LR_FULL=1"
setlocal DisableDelayedExpansion
if not defined LR_FULL goto run
"%~dp0LRGEXRestore.exe"
exit %ERRORLEVEL%
:run
"%~dp0LRGEXRestore.exe" %*
