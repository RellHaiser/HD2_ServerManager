//! Where the supervisor gets a server's status: the UDP query in production, a scripted stand-in in tests
//! (so tests need no sockets and can run on paused time).

use std::future::Future;
use std::time::Duration;

use hd2sm_core::model::GamePort;
use hd2sm_query::{QueryClient, QueryError, QueryResult, local_query_addr};

pub trait StatusProbe: Send + 'static {
    fn query(
        &mut self,
        port: GamePort,
    ) -> impl Future<Output = Result<QueryResult, QueryError>> + Send;
}

/// The real query, on a client bound when first used.
#[derive(Debug)]
pub struct UdpProbe {
    client: Option<QueryClient>,
    timeout: Duration,
}

impl UdpProbe {
    pub fn new(timeout: Duration) -> Self {
        Self {
            client: None,
            timeout,
        }
    }
}

impl Default for UdpProbe {
    fn default() -> Self {
        Self::new(hd2sm_query::DEFAULT_TIMEOUT)
    }
}

impl StatusProbe for UdpProbe {
    async fn query(&mut self, port: GamePort) -> Result<QueryResult, QueryError> {
        let client = match &mut self.client {
            Some(client) => client,
            None => self.client.insert(
                QueryClient::bind_local(self.timeout)
                    .await
                    .map_err(QueryError::Io)?,
            ),
        };
        client.query(local_query_addr(port)).await
    }
}
