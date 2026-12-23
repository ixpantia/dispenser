use super::super::events::ContainerNetworkEvent;
use super::super::schema::container_network_schema;
use arrow::array::{Date32Builder, Int64Builder, StringBuilder, TimestampMicrosecondBuilder};
use arrow::record_batch::RecordBatch;
use std::sync::Arc;

pub struct ContainerNetworkBuffer {
    date: Date32Builder,
    timestamp: TimestampMicrosecondBuilder,
    hostname: StringBuilder,
    service: StringBuilder,
    container_id: StringBuilder,
    interface: StringBuilder,
    rx_bytes_total: Int64Builder,
    tx_bytes_total: Int64Builder,
    rx_bytes: Int64Builder,
    tx_bytes: Int64Builder,
    interval_seconds: Int64Builder,

    count: usize,
}

impl ContainerNetworkBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            date: Date32Builder::with_capacity(capacity),
            timestamp: TimestampMicrosecondBuilder::with_capacity(capacity),
            hostname: StringBuilder::with_capacity(capacity, capacity * 64),
            service: StringBuilder::with_capacity(capacity, capacity * 64),
            container_id: StringBuilder::with_capacity(capacity, capacity * 64),
            interface: StringBuilder::with_capacity(capacity, capacity * 32),
            rx_bytes_total: Int64Builder::with_capacity(capacity),
            tx_bytes_total: Int64Builder::with_capacity(capacity),
            rx_bytes: Int64Builder::with_capacity(capacity),
            tx_bytes: Int64Builder::with_capacity(capacity),
            interval_seconds: Int64Builder::with_capacity(capacity),
            count: 0,
        }
    }

    pub fn push(&mut self, event: &ContainerNetworkEvent) {
        let date_days = (event.timestamp / (86400 * 1_000_000)) as i32;

        self.date.append_value(date_days);
        self.timestamp.append_value(event.timestamp);
        self.hostname.append_value(&event.hostname);
        self.service.append_value(&event.service);
        self.container_id.append_value(&event.container_id);
        self.interface.append_value(&event.interface);
        self.rx_bytes_total
            .append_value(event.rx_bytes_total as i64);
        self.tx_bytes_total
            .append_value(event.tx_bytes_total as i64);
        self.rx_bytes.append_value(event.rx_bytes as i64);
        self.tx_bytes.append_value(event.tx_bytes as i64);
        self.interval_seconds.append_value(event.interval_seconds);

        self.count += 1;
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn into_record_batch(mut self) -> arrow::error::Result<RecordBatch> {
        let schema = container_network_schema();

        RecordBatch::try_new(
            schema,
            vec![
                Arc::new(self.date.finish()),
                Arc::new(self.timestamp.finish().with_timezone("UTC")),
                Arc::new(self.hostname.finish()),
                Arc::new(self.service.finish()),
                Arc::new(self.container_id.finish()),
                Arc::new(self.interface.finish()),
                Arc::new(self.rx_bytes_total.finish()),
                Arc::new(self.tx_bytes_total.finish()),
                Arc::new(self.rx_bytes.finish()),
                Arc::new(self.tx_bytes.finish()),
                Arc::new(self.interval_seconds.finish()),
            ],
        )
    }
}
