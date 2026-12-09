use std::ffi::c_void;

#[repr(C)]
#[allow(non_snake_case)]
struct MIB_TCPROW_OWNER_PID {
    dwState: u32,
    dwLocalAddr: u32,
    dwLocalPort: u32,
    dwRemoteAddr: u32,
    dwRemotePort: u32,
    dwOwningPid: u32,
}

#[repr(C)]
#[allow(non_snake_case)]
struct MIB_TCP6ROW_OWNER_PID {
    ucLocalAddr: [u8; 16],
    dwLocalScopeId: u32,
    dwLocalPort: u32,
    ucRemoteAddr: [u8; 16],
    dwRemoteScopeId: u32,
    dwRemotePort: u32,
    dwState: u32,
    dwOwningPid: u32,
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(
        pTcpTable: *mut c_void,
        pdwSize: *mut u32,
        bOrder: i32,
        ulAf: u32,
        TableClass: u32,
        Reserved: u32,
    ) -> u32;
}

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;
const TCP_TABLE_OWNER_PID_ALL: u32 = 5;
const MIB_TCP_STATE_ESTAB: u32 = 5;
// Observe the game connection for diagnostics; authentication is checked separately.
const BATTLE_NET_READINESS_PORTS: &[u16] = &[1119];
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

fn tcp_connection_indicates_online_readiness(
    target_pid: u32,
    owning_pid: u32,
    state: u32,
    remote_port: u16,
) -> bool {
    owning_pid == target_pid
        && state == MIB_TCP_STATE_ESTAB
        && BATTLE_NET_READINESS_PORTS.contains(&remote_port)
}

struct TcpTableSnapshot {
    words: Vec<u32>,
    byte_len: usize,
}

fn query_tcp_table(address_family: u32) -> Option<TcpTableSnapshot> {
    unsafe {
        let mut required_size = 0u32;
        let initial_result = GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut required_size,
            0,
            address_family,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if initial_result != 0 && initial_result != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }

        // TCP 表可能在两次 API 调用之间增长；按 API 返回的新尺寸有界重试。
        for _ in 0..3 {
            if required_size < std::mem::size_of::<u32>() as u32 {
                return None;
            }

            // Vec<u32> 为 C 结构体解析提供所需的 4 字节对齐。
            let word_count = (required_size as usize).div_ceil(std::mem::size_of::<u32>());
            let mut words = vec![0u32; word_count];
            let capacity_bytes = words.len() * std::mem::size_of::<u32>();
            let mut returned_size = capacity_bytes as u32;
            let result = GetExtendedTcpTable(
                words.as_mut_ptr() as *mut c_void,
                &mut returned_size,
                0,
                address_family,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            );
            if result == 0 {
                return Some(TcpTableSnapshot {
                    words,
                    byte_len: (returned_size as usize).min(capacity_bytes),
                });
            }
            if result != ERROR_INSUFFICIENT_BUFFER {
                return None;
            }
            required_size = returned_size;
        }
    }
    None
}

fn tcp_table_indicates_online_readiness<Row>(
    snapshot: &TcpTableSnapshot,
    target_pid: u32,
    row_fields: impl Fn(&Row) -> (u32, u32, u16),
) -> bool {
    let header_size = std::mem::size_of::<u32>();
    if snapshot.byte_len < header_size || std::mem::align_of::<Row>() > std::mem::align_of::<u32>()
    {
        return false;
    }

    let reported_entries = snapshot.words[0] as usize;
    let max_entries = (snapshot.byte_len - header_size) / std::mem::size_of::<Row>();
    let actual_entries = reported_entries.min(max_entries);
    let rows_ptr = unsafe { (snapshot.words.as_ptr() as *const u8).add(header_size) as *const Row };

    for index in 0..actual_entries {
        let row = unsafe { &*rows_ptr.add(index) };
        let (owning_pid, state, remote_port) = row_fields(row);
        if tcp_connection_indicates_online_readiness(target_pid, owning_pid, state, remote_port) {
            return true;
        }
    }
    false
}

fn tcp4_indicates_online_readiness(pid: u32) -> bool {
    query_tcp_table(AF_INET).is_some_and(|snapshot| {
        tcp_table_indicates_online_readiness(&snapshot, pid, |row: &MIB_TCPROW_OWNER_PID| {
            (
                row.dwOwningPid,
                row.dwState,
                u16::from_be((row.dwRemotePort & 0xFFFF) as u16),
            )
        })
    })
}

fn tcp6_indicates_online_readiness(pid: u32) -> bool {
    query_tcp_table(AF_INET6).is_some_and(|snapshot| {
        tcp_table_indicates_online_readiness(&snapshot, pid, |row: &MIB_TCP6ROW_OWNER_PID| {
            (
                row.dwOwningPid,
                row.dwState,
                u16::from_be((row.dwRemotePort & 0xFFFF) as u16),
            )
        })
    })
}

/// Observe established connections owned by the selected game PID.
pub(crate) fn check_game_connected(pid: u32) -> bool {
    tcp4_indicates_online_readiness(pid) || tcp6_indicates_online_readiness(pid)
}

#[cfg(test)]
mod network_readiness_tests {
    use super::tcp_connection_indicates_online_readiness;

    #[test]
    fn readiness_rejects_other_processes_and_non_established_connections() {
        assert!(tcp_connection_indicates_online_readiness(42, 42, 5, 1119));
        assert!(!tcp_connection_indicates_online_readiness(42, 42, 5, 443));
        assert!(!tcp_connection_indicates_online_readiness(42, 7, 5, 1119));
        assert!(!tcp_connection_indicates_online_readiness(42, 42, 2, 1119));
    }
}
