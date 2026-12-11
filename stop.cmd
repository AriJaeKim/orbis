@echo off
fw-daemon --stop %*
exit /b %ERRORLEVEL%
