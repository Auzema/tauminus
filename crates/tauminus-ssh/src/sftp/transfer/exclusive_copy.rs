// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{RawError, Sftp, SftpError, server_error};
use crate::sftp::ssh_string;
use russh_sftp::protocol::{Packet, StatusCode};

// A bounded operation on the server leaves cancellation points between
// replies and avoids asking one request to copy a whole disk-sized file.
const SERVER_RANGE: u64 = 8 * 1024 * 1024;

pub(super) async fn copy(
    sftp: &Sftp,
    source: &str,
    output: &str,
    size: u64,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<(), SftpError> {
    let check = || {
        if cancelled() {
            Err(SftpError::Cancelled)
        } else {
            Ok(())
        }
    };
    let mut offset = 0;
    while sftp.copy_data && offset < size {
        check()?;
        let count = SERVER_RANGE.min(size - offset);
        let mut payload = Vec::new();
        ssh_string(&mut payload, source);
        payload.extend(offset.to_be_bytes());
        payload.extend(count.to_be_bytes());
        ssh_string(&mut payload, output);
        payload.extend(offset.to_be_bytes());
        let status = match sftp.raw.extended("copy-data", payload).await {
            Ok(Packet::Status(status)) | Err(RawError::Status(status)) => status,
            Err(error) => return Err(server_error(error)),
            Ok(_) => return Err(SftpError::Server("unexpected SFTP copy-data reply".into())),
        };
        match status.status_code {
            StatusCode::Ok => offset += count,
            StatusCode::OpUnsupported => break,
            StatusCode::PermissionDenied | StatusCode::Failure => {
                // Some servers decline an extension with a generic failure.
                // Only switch protocols if this range left the handle intact.
                let attrs = sftp.raw.fstat(output).await.map_err(server_error)?.attrs;
                if attrs.size == Some(offset) {
                    break;
                }
                return Err(server_error(RawError::Status(status)));
            }
            _ => return Err(server_error(RawError::Status(status))),
        }
    }

    if offset < size {
        let chunk = sftp.read_len.min(sftp.write_len);
        let read = |at: u64| async move {
            if at == size {
                return Ok(Vec::new());
            }
            let count = u32::try_from((size - at).min(u64::from(chunk))).unwrap_or(chunk);
            let data = sftp
                .raw
                .read(source, at, count)
                .await
                .map_err(server_error)?
                .data;
            if data.is_empty() || data.len() > count as usize {
                return Err(SftpError::Changed);
            }
            Ok(data)
        };

        // Read ahead during each WRITE acknowledgement. Only one WRITE is
        // outstanding, so servers requiring contiguous appends also work.
        // A short READ advances by exactly the bytes returned.
        check()?;
        let mut data = read(offset).await?;
        while offset < size {
            check()?;
            let next = offset + data.len() as u64;
            let write = async {
                sftp.raw
                    .write(output, offset, data)
                    .await
                    .map(drop)
                    .map_err(server_error)
            };
            ((), data) = tokio::try_join!(write, read(next))?;
            offset = next;
        }
    }
    check()
}
