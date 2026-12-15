'use strict';

const React = require('react');
const { StyleSheet, Text, View } = require('react-native');

function RnCoveredCard() {
  return React.createElement(
    View,
    { style: styles.root },
    React.createElement(
      Text,
      { style: styles.corner, testID: 'corner-target' },
      'Corner RN target',
    ),
    React.createElement(
      View,
      { style: styles.card, testID: 'rounded-card' },
      React.createElement(Text, { style: styles.cardText }, 'Rounded RN card'),
    ),
  );
}

const styles = StyleSheet.create({
  root: { flex: 1, backgroundColor: '#102028' },
  corner: { position: 'absolute', top: 0, left: 0, fontSize: 20, color: '#ffffff' },
  card: {
    position: 'absolute',
    top: 0,
    left: 0,
    right: 0,
    bottom: 0,
    borderRadius: 160,
    backgroundColor: '#202020',
    alignItems: 'center',
    justifyContent: 'center',
  },
  cardText: { fontSize: 28, color: '#ffffff' },
});

module.exports = { __esModule: true, default: RnCoveredCard };
