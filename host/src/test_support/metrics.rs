//! Reading back what the code under test recorded in this process's metrics.

use opentelemetry::KeyValue;
use opentelemetry_sdk::metrics::{
    InMemoryMetricExporter, PeriodicReader, SdkMeterProvider,
    data::{
        AggregatedMetrics, HistogramDataPoint, MetricData, ResourceMetrics, ScopeMetrics,
        SumDataPoint,
    },
};
use std::collections::BTreeMap;

/// Collects this process's metrics. Instruments bind to the first provider they
/// see, so this must come before the code under test, in a process of its own.
pub struct CountedMetrics {
    provider: SdkMeterProvider,
    exporter: InMemoryMetricExporter,
}

impl CountedMetrics {
    #[must_use]
    pub fn install() -> Self {
        let exporter = InMemoryMetricExporter::default();
        let reader = PeriodicReader::builder(exporter.clone()).build();
        let provider = SdkMeterProvider::builder().with_reader(reader).build();
        opentelemetry::global::set_meter_provider(provider.clone());
        Self { provider, exporter }
    }

    /// Requires the counter `name` to stand at `value`, or the histogram `name` to
    /// hold `value` values, for exactly `attributes`. One never recorded is at zero.
    ///
    /// # Panics
    ///
    /// Panics if it is not, or if the metrics cannot be collected.
    pub fn assert(&self, name: &str, attributes: &[(&str, &str)], value: u64) {
        let flushed = self.provider.force_flush();
        assert!(flushed.is_ok(), "flush: {flushed:?}");
        let finished = self.exporter.get_finished_metrics();
        assert!(finished.is_ok(), "metrics: {finished:?}");
        let finished = finished.unwrap_or_default();
        let wanted: BTreeMap<String, String> = attributes
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        let mut found = 0;
        let named = finished
            .last()
            .into_iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .filter(|metric| metric.name() == name);
        for metric in named {
            if let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() {
                let points = sum
                    .data_points()
                    .filter(|point| text(point.attributes()) == wanted);
                found += points.map(SumDataPoint::value).sum::<u64>();
            }
            if let AggregatedMetrics::U64(MetricData::Histogram(histogram)) = metric.data() {
                let points = histogram.data_points();
                let points = points.filter(|point| text(point.attributes()) == wanted);
                found += points.map(HistogramDataPoint::count).sum::<u64>();
            }
        }
        assert_eq!(found, value, "{name} {attributes:?}");
    }
}

fn text<'a>(attributes: impl Iterator<Item = &'a KeyValue>) -> BTreeMap<String, String> {
    attributes
        .map(|pair| (pair.key.as_str().to_owned(), pair.value.to_string()))
        .collect()
}
