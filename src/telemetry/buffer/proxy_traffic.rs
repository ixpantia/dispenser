use super::super::events::ProxyTrafficEvent;
use super::super::schema::proxy_traffic_schema;
use arrow::array::{
    BooleanBuilder, Date32Builder, Int64Builder, StringBuilder, TimestampMicrosecondBuilder,
};
use arrow::record_batch::RecordBatch;
use std::sync::Arc;

pub struct ProxyTrafficBuffer {
    date: Date32Builder,
    timestamp: TimestampMicrosecondBuilder,
    hostname: StringBuilder,
    service: StringBuilder,
    host: StringBuilder,
    endpoint: StringBuilder,
    client_ip: StringBuilder,
    is_other: BooleanBuilder,
    requests: Int64Builder,
    request_bytes: Int64Builder,
    response_bytes: Int64Builder,
    interval_seconds: Int64Builder,

    count: usize,
}

impl ProxyTrafficBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            date: Date32Builder::with_capacity(capacity),
            timestamp: TimestampMicrosecondBuilder::with_capacity(capacity),
            hostname: StringBuilder::with_capacity(capacity, capacity * 64),
            service: StringBuilder::with_capacity(capacity, capacity * 64),
            host: StringBuilder::with_capacity(capacity, capacity * 128),
            endpoint: StringBuilder::with_capacity(capacity, capacity * 256),
            client_ip: StringBuilder::with_capacity(capacity, capacity * 64),
            is_other: BooleanBuilder::with_capacity(capacity),
            requests: Int64Builder::with_capacity(capacity),
            request_bytes: Int64Builder::with_capacity(capacity),
            response_bytes: Int64Builder::with_capacity(capacity),
            interval_seconds: Int64Builder::with_capacity(capacity),
            count: 0,
        }
    }

    pub fn push(&mut self, event: &ProxyTrafficEvent) {
        let date_days = (event.timestamp / (86400 * 1_000_000)) as i32;

        self.date.append_value(date_days);
        self.timestamp.append_value(event.timestamp);
        self.hostname.append_value(&event.hostname);
        self.service.append_value(&event.service);
        self.host.append_option(event.host.as_deref());
        self.endpoint.append_option(event.endpoint.as_deref());
        self.client_ip.append_option(event.client_ip.as_deref());
        self.is_other.append_value(event.is_other);
        self.requests.append_value(event.requests as i64);
        self.request_bytes.append_value(event.request_bytes as i64);
        self.response_bytes
            .append_value(event.response_bytes as i64);
        self.interval_seconds.append_value(event.interval_seconds);

        self.count += 1;
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn into_record_batch(mut self) -> arrow::error::Result<RecordBatch> {
        let schema = proxy_traffic_schema();

        RecordBatch::try_new(
            schema,
            vec![
                Arc::new(self.date.finish()),
                Arc::new(self.timestamp.finish().with_timezone("UTC")),
                Arc::new(self.hostname.finish()),
                Arc::new(self.service.finish()),
                Arc::new(self.host.finish()),
                Arc::new(self.endpoint.finish()),
                Arc::new(self.client_ip.finish()),
                Arc::new(self.is_other.finish()),
                Arc::new(self.requests.finish()),
                Arc::new(self.request_bytes.finish()),
                Arc::new(self.response_bytes.finish()),
                Arc::new(self.interval_seconds.finish()),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(is_other: bool) -> ProxyTrafficEvent {
        ProxyTrafficEvent {
            timestamp: 1_700_000_000_000_000,
            hostname: "host".to_string(),
            service: "svc".to_string(),
            host: (!is_other).then(|| "example.com".to_string()),
            endpoint: (!is_other).then(|| "/api/:id".to_string()),
            client_ip: (!is_other).then(|| "203.0.113.10".to_string()),
            is_other,
            requests: 3,
            request_bytes: 10,
            response_bytes: 20,
            interval_seconds: 300,
        }
    }

    #[test]
    fn builds_record_batch_with_nullable_other_fields() {
        let mut buffer = ProxyTrafficBuffer::new(2);
        buffer.push(&event(false));
        buffer.push(&event(true));

        let batch = buffer.into_record_batch().unwrap();

        assert_eq!(batch.num_rows(), 2);
        assert_eq!(batch.num_columns(), 12);
        assert_eq!(batch.schema(), proxy_traffic_schema());
    }
}
